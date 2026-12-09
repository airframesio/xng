//! Links the stations xng feeds to the signed-in Airframes account.
//!
//! Once `xng atc login` has signed this install in, every station xng feeds
//! is registered with `POST /feeder/station` (the feeder token): Airframes
//! answers the account's station with the station's UUID (even after a
//! rename on the website), else the account's station with its name, else
//! the ownerless station already feeding under its UUID (claimed), else a
//! new one. It never makes a second station for one xng station.
//!
//! The answer is saved for the station's slot in `station-uuids.json`
//! (`outputs::station_uuid`): the UUID, unless one is set explicitly, and the
//! station's name on Airframes, which replaces the configured `station-id`.
//! Feeds switch to them at once, and later runs start with them. The ATC
//! feeder's station is only looked up (Airframes creates it from the ATC
//! feed), for its name.
//!
//! Registration runs at start, again every [`RESYNC`] and as soon as a
//! sign-in appears. `XNG_STATION_SYNC=off` turns it off.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::airband::atc_auth;
use crate::outputs::station_uuid;

/// How often stations are registered again (picks up renames on the website).
pub const RESYNC: Duration = Duration::from_secs(6 * 3600);
/// How often a signed-out install checks for a sign-in.
const SIGN_IN_CHECK: Duration = Duration::from_secs(60);
/// After a failed registration (server down), try again this soon.
const RETRY: Duration = Duration::from_secs(10 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// One station to register: the slot its UUID is saved under and what this
/// run feeds it as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StationLink {
    pub slot: String,
    pub ident: String,
    pub uuid: String,
    /// `/feeder/station` `source_type` (`acars`, `vdl`, ..., `atc`).
    pub source_type: &'static str,
    /// The UUID is set in the config or environment: never replaced.
    pub explicit_uuid: bool,
}

/// A station's ident and UUID changed: feeds sent as `from` go out as `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renamed {
    pub from: (String, String),
    pub to: (String, String),
}

/// `/feeder/station` `source_type` for a mode, or `None` for modes Airframes
/// does not register stations for (sonde stations come from SondeHub).
pub fn source_type(mode: xng_types::Mode) -> Option<&'static str> {
    use xng_types::Mode;
    Some(match mode {
        Mode::AcarsPoa => "acars",
        Mode::Vdl2 => "vdl",
        Mode::Hfdl => "hfdl",
        Mode::AeroL | Mode::AeroC => "aero-acars",
        Mode::Iridium => "iridium-acars",
        Mode::Ais => "ais",
        _ => return None,
    })
}

pub fn enabled() -> bool {
    !matches!(
        std::env::var("XNG_STATION_SYNC").map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Ok("off" | "0" | "false" | "no")
    )
}

/// What Airframes answered for one station.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// The station's UUID and name there.
    Station { uuid: String, ident: String },
    /// Not registered, and trying again will not help until something
    /// changes (name or UUID taken by another station, no ATC station yet).
    Refused(String),
    /// Server unreachable or failing: try again later.
    Failed(String),
}

fn post_station(api: &str, token: &str, link: &StationLink) -> Answer {
    let url = format!("{}/feeder/station", api.trim_end_matches('/'));
    let body = serde_json::json!({
        "ident": link.ident,
        "uuid": link.uuid,
        "source_type": link.source_type,
    });
    let resp = ureq::post(&url)
        .timeout(HTTP_TIMEOUT)
        .set("Authorization", &format!("Bearer {token}"))
        .set("User-Agent", concat!("xng/", env!("CARGO_PKG_VERSION")))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    let (status, text) = match resp {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => return Answer::Failed(e.to_string()),
    };
    read_answer(status, &text)
}

fn read_answer(status: u16, text: &str) -> Answer {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    if (200..300).contains(&status) {
        let st = &v["station"];
        return match (st["uuid"].as_str().and_then(station_uuid::parse), st["ident"].as_str()) {
            (Some(uuid), Some(ident)) if !ident.trim().is_empty() => {
                Answer::Station { uuid, ident: ident.trim().to_string() }
            }
            _ => Answer::Failed(format!("HTTP {status}: no station in the answer")),
        };
    }
    let what = v["message"]
        .as_str()
        .or_else(|| v["error"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("HTTP {status}"));
    let code = v["error"].as_str().unwrap_or("");
    match status {
        400 | 404 | 409 => Answer::Refused(if code.is_empty() { what } else { format!("{code}: {what}") }),
        _ => Answer::Failed(format!("HTTP {status}: {what}")),
    }
}

/// Registers `links`, saves the answers in the map at `map`, and returns the
/// links as they stand now, what was renamed, and whether to try again soon
/// (the server could not be reached for some).
fn sync_once(
    links: &[StationLink],
    map: &Path,
    post: &mut dyn FnMut(&StationLink) -> Answer,
) -> (Vec<StationLink>, Vec<Renamed>, bool) {
    let mut out = Vec::with_capacity(links.len());
    let mut renamed = Vec::new();
    let mut retry = false;
    for link in links {
        let mut now = link.clone();
        match post(link) {
            Answer::Station { uuid, ident } => {
                if link.explicit_uuid && uuid != link.uuid {
                    tracing::warn!(
                        "station {}: Airframes knows it as {ident} ({uuid}), not the station-uuid {} set here; keeping the set one",
                        link.ident,
                        link.uuid
                    );
                } else {
                    let save_uuid = (!link.explicit_uuid).then_some(uuid.as_str());
                    station_uuid::link_at(map, &link.slot, save_uuid, &ident);
                    now.uuid = uuid;
                    now.ident = ident;
                }
            }
            Answer::Refused(why) => {
                tracing::warn!("station {}: not linked to your Airframes account ({why})", link.ident);
            }
            Answer::Failed(why) => {
                tracing::info!("station {}: registration with Airframes failed, trying later ({why})", link.ident);
                retry = true;
            }
        }
        if now != *link {
            if now.ident != link.ident {
                tracing::info!("station {}: named {} on Airframes; feeding as {}", link.ident, now.ident, now.ident);
            }
            renamed.push(Renamed {
                from: (link.ident.clone(), link.uuid.clone()),
                to: (now.ident.clone(), now.uuid.clone()),
            });
        }
        out.push(now);
    }
    (out, renamed, retry)
}

/// Whether `creds` holds a sign-in (a refresh token).
fn signed_in(creds: &Path) -> bool {
    atc_auth::load(creds).is_ok_and(|c| c.refresh_token.is_some())
}

/// Registers `links` in the background for as long as the process runs and
/// sends each change on `changes` (also when nobody listens). Does nothing
/// when there is nothing to register or `XNG_STATION_SYNC=off`.
pub fn spawn(links: Vec<StationLink>, creds: Option<PathBuf>, changes: Option<mpsc::UnboundedSender<Vec<Renamed>>>) {
    if links.is_empty() || !enabled() {
        return;
    }
    let creds = creds.unwrap_or_else(atc_auth::default_path);
    let map = station_uuid::default_path();
    let spawned = std::thread::Builder::new().name("xng-station-link".into()).spawn(move || {
        let mut links = dedupe(links);
        loop {
            if !signed_in(&creds) {
                std::thread::sleep(SIGN_IN_CHECK);
                continue;
            }
            let token = match atc_auth::refresh(&creds) {
                Ok(t) => t,
                Err(e) => {
                    if !atc_auth::is_signed_out(&e) {
                        tracing::debug!("station link: no access token yet ({e:#})");
                    }
                    std::thread::sleep(if atc_auth::is_signed_out(&e) { SIGN_IN_CHECK } else { RETRY });
                    continue;
                }
            };
            let api = atc_auth::load(&creds)
                .ok()
                .and_then(|c| c.api)
                .unwrap_or_else(|| atc_auth::DEFAULT_API.to_string());
            let (now, renamed, retry) = sync_once(&links, &map, &mut |l| post_station(&api, &token.token, l));
            links = now;
            if !renamed.is_empty() {
                if let Some(tx) = &changes {
                    let _ = tx.send(renamed);
                }
            }
            std::thread::sleep(if retry { RETRY } else { RESYNC });
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("station link: not started: {e}");
    }
}

/// One link per slot (several sessions can share one station).
fn dedupe(links: Vec<StationLink>) -> Vec<StationLink> {
    let mut seen = std::collections::HashSet::new();
    links.into_iter().filter(|l| seen.insert(l.slot.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(slot: &str, ident: &str, uuid: &str, explicit: bool) -> StationLink {
        StationLink { slot: slot.into(), ident: ident.into(), uuid: uuid.into(), source_type: "vdl", explicit_uuid: explicit }
    }

    fn map() -> PathBuf {
        let d = std::env::temp_dir().join(format!("xng-station-link-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("station-uuids.json")
    }

    const LOCAL: &str = "11111111-1111-4111-8111-111111111111";
    const THEIRS: &str = "3f2b8c1e-7d4a-4c9e-9b1f-2a6e5d4c3b2a";

    #[test]
    fn reads_answers() {
        assert_eq!(
            read_answer(200, &format!(r#"{{"station":{{"id":1,"uuid":"{}","ident":"XX-NEW"}},"created":false}}"#, THEIRS.to_uppercase())),
            Answer::Station { uuid: THEIRS.into(), ident: "XX-NEW".into() }
        );
        assert!(matches!(read_answer(201, "{}"), Answer::Failed(_)));
        assert_eq!(
            read_answer(409, r#"{"error":"station_uuid_taken","message":"Claim it"}"#),
            Answer::Refused("station_uuid_taken: Claim it".into())
        );
        assert!(matches!(read_answer(404, ""), Answer::Refused(_)));
        assert!(matches!(read_answer(401, r#"{"message":"Unauthorized"}"#), Answer::Failed(_)));
        assert!(matches!(read_answer(503, "<html>"), Answer::Failed(_)));
    }

    #[test]
    fn takes_the_platform_uuid_and_name() {
        let path = map();
        let links = vec![link("base", "XX-KSEA", LOCAL, false), link("mode:hfdl", "XX-HF", LOCAL, false)];
        let (now, renamed, retry) = sync_once(&links, &path, &mut |l| {
            if l.slot == "base" {
                Answer::Station { uuid: THEIRS.into(), ident: "XX-RENAMED".into() }
            } else {
                Answer::Station { uuid: l.uuid.clone(), ident: l.ident.clone() }
            }
        });
        assert!(!retry);
        assert_eq!((now[0].ident.as_str(), now[0].uuid.as_str()), ("XX-RENAMED", THEIRS));
        assert_eq!(now[1], links[1]);
        assert_eq!(renamed, vec![Renamed { from: ("XX-KSEA".into(), LOCAL.into()), to: ("XX-RENAMED".into(), THEIRS.into()) }]);
        assert_eq!(station_uuid::resolve_at(&path, "base", "XX-KSEA", None), THEIRS);
        assert_eq!(station_uuid::linked_name_at(&path, "base").as_deref(), Some("XX-RENAMED"));
        assert_eq!(station_uuid::linked_name_at(&path, "mode:hfdl").as_deref(), Some("XX-HF"));
    }

    #[test]
    fn keeps_an_explicit_uuid() {
        let path = map();
        // Same UUID: the name follows the website.
        let (now, ..) = sync_once(&[link("base", "XX-A", LOCAL, true)], &path, &mut |_| Answer::Station {
            uuid: LOCAL.into(),
            ident: "XX-B".into(),
        });
        assert_eq!(now[0].ident, "XX-B");
        assert_eq!(station_uuid::linked_name_at(&path, "base").as_deref(), Some("XX-B"));
        // Another station by name: nothing changes.
        let l = link("mode:vdl2", "XX-C", LOCAL, true);
        let (now, renamed, _) = sync_once(std::slice::from_ref(&l), &path, &mut |_| Answer::Station {
            uuid: THEIRS.into(),
            ident: "XX-C".into(),
        });
        assert_eq!(now[0], l);
        assert!(renamed.is_empty());
        assert_eq!(station_uuid::linked_name_at(&path, "mode:vdl2"), None);
    }

    #[test]
    fn refusals_change_nothing_and_failures_retry() {
        let path = map();
        let l = link("base", "XX-A", LOCAL, false);
        let (now, renamed, retry) =
            sync_once(std::slice::from_ref(&l), &path, &mut |_| Answer::Refused("station_ident_taken".into()));
        assert_eq!((now[0].clone(), renamed.len(), retry), (l.clone(), 0, false));
        let (_, _, retry) = sync_once(std::slice::from_ref(&l), &path, &mut |_| Answer::Failed("down".into()));
        assert!(retry);
        assert_eq!(station_uuid::linked_name_at(&path, "base"), None);
    }

    #[test]
    fn one_link_per_slot_and_source_types() {
        let l = dedupe(vec![link("base", "A", LOCAL, false), link("base", "A", LOCAL, false), link("x", "B", LOCAL, false)]);
        assert_eq!(l.len(), 2);
        assert_eq!(source_type(xng_types::Mode::Vdl2), Some("vdl"));
        assert_eq!(source_type(xng_types::Mode::AeroC), Some("aero-acars"));
        assert_eq!(source_type(xng_types::Mode::Sonde), None);
    }
}
