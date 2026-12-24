//! The channel list: which channels each running mode is programmed with, which
//! ones the networks themselves name, and which of those nobody is listening to.
//!
//! Every mode with a session is listed. The networks that name channels are
//! Inmarsat Aero and STD-C, VDL2, HFDL and ACARS; see [`mentions`].

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use xng_types::{Message, MessageBody};

/// A channel not named for this long is forgotten. Log-ons can be hours apart.
const NAMED_EXPIRE_S: u64 = 86_400;
/// The same for channels that come and go: voice, handed out per call, and the
/// HFDL frequencies in use, which follow the time of day.
const BRIEF_EXPIRE_S: u64 = 3_600;
/// A named channel this close to a programmed one is the same channel: the
/// config may allow for a receiver offset. Half of Inmarsat's 2.5 kHz spacing.
const SAME_HZ: u64 = 1_250;
/// Messages this far from their channel come from all over the band (Iridium);
/// Doppler alone stays below it.
const WHOLE_BAND_HZ: u64 = 100_000;
/// Satellites this close together (degrees) are received by the same antenna.
const SAME_SKY_DEG: f64 = 2.0;

/// The name a mode's channels are listed under.
fn service(mode: &str) -> &str {
    match mode {
        "acars" => "ACARS",
        "vdl2" => "VDL2",
        "hfdl" => "HFDL",
        "std-c" => "STD-C",
        "airband" => "Airband",
        "iridium" => "Iridium",
        "ais" => "AIS",
        "adsb" => "ADS-B",
        m if m.starts_with("aero") => "Aero",
        m => m,
    }
}

/// The frequencies a service can use, for those whose channels get named;
/// anything else is a misread number.
fn plausible(svc: &str, mhz: f64) -> bool {
    match svc {
        "Aero" | "STD-C" => (1525.0..1559.0).contains(&mhz),
        "ACARS" | "VDL2" => (118.0..137.0).contains(&mhz),
        "HFDL" => (2.0..30.0).contains(&mhz),
        _ => false,
    }
}

#[derive(Default)]
struct Programmed {
    frames: u64,
    seen: Option<u64>,
    /// What the channel says about itself.
    label: Option<String>,
    /// Messages come from all over the band, not from this frequency.
    whole_band: bool,
}

#[derive(Default)]
struct Named {
    count: u64,
    first: u64,
    last: u64,
    uses: BTreeSet<&'static str>,
    stations: BTreeSet<String>,
    /// Longitude (degrees east) of the satellites it is a start channel of, by id.
    satellites: BTreeMap<u64, f64>,
    bit_rate: Option<u64>,
    spot_beam: bool,
}

/// One service's channels, by frequency in Hz.
#[derive(Default)]
struct Service {
    programmed: BTreeMap<u64, Programmed>,
    named: BTreeMap<u64, Named>,
    /// Lowest and highest frequency each session's radio receives.
    bands: Vec<(f64, f64)>,
    /// A sonde scanner covers its whole band; what it finds away from the
    /// programmed channels counts on one row, at the capture's center. Center
    /// and half the sample rate of each scanner.
    scans: Vec<(u64, u64)>,
}

#[derive(Default)]
pub struct ChannelList(BTreeMap<String, Service>);

/// One mention of a channel in a message.
#[derive(Default)]
struct Mention {
    service: &'static str,
    mhz: Option<f64>,
    usage: &'static str,
    station: Option<String>,
    /// Id and longitude (degrees east), for start channels.
    satellite: Option<(u64, f64)>,
    bit_rate: Option<u64>,
    spot_beam: bool,
}

impl ChannelList {
    /// The list for `sessions` (descriptors as in `/api/state`).
    pub fn new(sessions: &[Value]) -> Self {
        let mut list = Self::default();
        for s in sessions {
            let Some(mode) = s["mode"].as_str() else { continue };
            let svc = list.0.entry(service(mode).to_string()).or_default();
            for mhz in s["channels"].as_array().into_iter().flatten().filter_map(Value::as_f64) {
                svc.programmed.entry(hz(mhz)).or_default();
            }
            if let (Some(center), Some(rate)) = (s["center_mhz"].as_f64(), s["sample_rate"].as_f64()) {
                let half = s["usable_hz"].as_f64().unwrap_or(rate * 0.8) / 2.0;
                svc.bands.push((center * 1e6 - half, center * 1e6 + half));
                if mode == "sonde" {
                    svc.scans.push((hz(center), (rate / 2.0) as u64));
                    if svc.programmed.is_empty() {
                        svc.programmed.insert(hz(center), Programmed { whole_band: true, ..Programmed::default() });
                    }
                }
            }
        }
        list
    }

    /// Take in one message. Those that failed a check count too where they are
    /// still a reading (LoRa without a payload CRC, NAVTEX, time signals), but
    /// not damaged ACARS or a navaid interval with no carrier, and no channel
    /// name is taken from them.
    pub fn update(&mut self, m: &Message, now: u64) {
        if !m.decode.crc_ok && matches!(m.body, MessageBody::Acars(_) | MessageBody::Navaid { .. }) {
            return;
        }
        // A transcript repeats a transmission that was already counted.
        let airband = match &m.body {
            MessageBody::Airband { kind, .. } => kind.as_str(),
            _ => "",
        };
        if airband == "transcript" {
            return;
        }
        // The programmed channel; `frequency_hz` can be a measured carrier.
        let channel = m.source.channel.as_ref().map_or(m.frequency_hz, |c| c.frequency_hz);
        // Second reports of one event: a transmission's start, and a channel
        // list whose first unit was already reported.
        let repeat = airband == "tx_start"
            || matches!(&m.body, MessageBody::Aero { kind, .. } if matches!(kind.as_str(), "pr-channel-list" | "t-channel-list"));
        if let Some(p) = self.0.get_mut(service(m.mode.as_str())).and_then(|s| s.heard_on(channel)) {
            p.frames += u64::from(!repeat);
            p.seen = Some(now);
            p.whole_band |= channel.abs_diff(m.frequency_hz) > WHOLE_BAND_HZ;
            if let MessageBody::StdC { name, details, .. } = &m.body {
                if name == "bulletin-board" {
                    p.label = les(&details["sat_les"]);
                }
            }
        }
        if !m.decode.crc_ok {
            return;
        }
        for c in mentions(&m.body) {
            // Only for services that run here: the others have no list.
            if let Some(svc) = self.0.get_mut(c.service) {
                svc.name(c, now);
            }
        }
    }

    /// Every channel, programmed or named, by service and frequency. `state` is
    /// `monitored`, or for the others `other-satellite`, `voice`, `out-of-band`
    /// or `not-monitored`: the last is what could be added to the config.
    pub fn snapshot(&mut self, now: u64) -> Vec<Value> {
        self.0.iter_mut().flat_map(|(name, svc)| svc.snapshot(name, now)).collect()
    }
}

impl Service {
    /// The programmed channel a message on `channel` belongs to.
    fn heard_on(&mut self, channel: u64) -> Option<&mut Programmed> {
        if self.programmed.contains_key(&channel) {
            return self.programmed.get_mut(&channel);
        }
        // The scanner whose band it is in, or else the nearest.
        let (center, _) = self.scans.iter().copied().min_by_key(|(c, half)| (c.abs_diff(channel) > *half, c.abs_diff(channel)))?;
        let row = self.programmed.entry(center).or_default();
        row.whole_band = true;
        Some(row)
    }

    fn name(&mut self, c: Mention, now: u64) {
        let Some(mhz) = c.mhz.filter(|f| plausible(c.service, *f)) else { return };
        let near = self.programmed.keys().copied().min_by_key(|f| f.abs_diff(hz(mhz)));
        let freq = near.filter(|f| f.abs_diff(hz(mhz)) < SAME_HZ).unwrap_or(hz(mhz));
        let n = self.named.entry(freq).or_insert_with(|| Named { first: now, ..Named::default() });
        n.count += 1;
        n.last = now;
        n.uses.insert(c.usage);
        n.stations.extend(c.station);
        n.satellites.extend(c.satellite);
        n.bit_rate = c.bit_rate.or(n.bit_rate);
        n.spot_beam = c.spot_beam;
    }

    fn snapshot(&mut self, name: &str, now: u64) -> Vec<Value> {
        self.named.retain(|_, n| {
            let brief = n.uses.iter().all(|u| matches!(*u, "voice" | "in use"));
            n.last + if brief { BRIEF_EXPIRE_S } else { NAMED_EXPIRE_S } >= now
        });
        // A satellite is in view if one of its start channels decodes here, or
        // if it is next to one that does.
        let heard: Vec<f64> = self
            .named
            .iter()
            .filter(|(f, _)| self.programmed.get(*f).is_some_and(|p| p.frames > 0))
            .flat_map(|(_, n)| n.satellites.values().copied())
            .collect();
        let in_view = |lon: &f64| heard.iter().any(|h| ((h - lon + 540.0).rem_euclid(360.0) - 180.0).abs() <= SAME_SKY_DEG);
        let only = |n: &Named, usage: &str| n.uses.iter().all(|u| *u == usage);
        let freqs: BTreeSet<u64> = self.programmed.keys().chain(self.named.keys()).copied().collect();
        freqs
            .into_iter()
            .map(|f| {
                let (p, n) = (self.programmed.get(&f), self.named.get(&f));
                let in_band = self.bands.iter().any(|b| (b.0..=b.1).contains(&(f as f64)));
                let state = match (p, n) {
                    (Some(_), _) => "monitored",
                    (_, Some(n)) if only(n, "start") && !n.satellites.values().any(in_view) => "other-satellite",
                    (_, Some(n)) if only(n, "voice") => "voice",
                    _ if !in_band => "out-of-band",
                    _ => "not-monitored",
                };
                json!({
                    "service": name,
                    "freq_hz": f,
                    "state": state,
                    "frames": p.map(|p| p.frames),
                    "seen": p.and_then(|p| p.seen),
                    "label": p.and_then(|p| if p.whole_band { Some("whole band") } else { p.label.as_deref() }),
                    "named": n.map(|n| json!({
                        "count": n.count, "first": n.first, "last": n.last, "uses": n.uses, "stations": n.stations,
                        "satellites": n.satellites.iter().map(|(id, lon)| json!({ "id": id, "lon": lon })).collect::<Vec<_>>(),
                        "bit_rate": n.bit_rate, "spot_beam": n.spot_beam,
                    })),
                })
            })
            .collect()
    }
}

fn hz(mhz: f64) -> u64 {
    (mhz * 1e6).round() as u64
}

/// An STD-C station: its name, or its number if it isn't in the list of names.
fn les(sat_les: &Value) -> Option<String> {
    let number = || sat_les["les"].as_u64().map(|n| format!("LES {n:03}"));
    sat_les["les_name"].as_str().map(str::to_string).or_else(number)
}

/// `:;` tells an aircraft to move to the frequency in the text, in kHz.
fn acars_retune(text: &str) -> Option<f64> {
    let khz = text.trim();
    (khz.len() == 6).then(|| khz.parse::<u32>().ok()).flatten().map(|k| f64::from(k) / 1000.0)
}

/// The VDL2 frequencies a ground station announces in a version 2 squitter
/// (ARINC 620): 23 fixed characters, then lists joined by `-`, each `V` and the
/// frequency in kHz for VDL2, and free text after `/`.
fn squitter_vdl2(text: &str) -> Vec<Mention> {
    let Some(lists) = text.get(23..).filter(|_| text.starts_with("02")) else { return Vec::new() };
    let station = text.get(7..11).map(str::to_string);
    let lists = lists.split('/').next().unwrap_or_default().split('-');
    lists
        .filter_map(|l| l.strip_prefix('V')?.get(..6)?.parse::<u32>().ok())
        .map(|khz| Mention {
            service: "VDL2",
            mhz: Some(f64::from(khz) / 1000.0),
            usage: "station",
            station: station.clone(),
            ..Mention::default()
        })
        .collect()
}

/// The channels a message names: for Inmarsat its downlink channels, for VDL2
/// the autotune and ground station frequencies, for HFDL what the squitters say
/// is in use, and for ACARS the retune command and the squitters' VDL2 channels.
fn mentions(body: &MessageBody) -> Vec<Mention> {
    match body {
        MessageBody::Acars(a) => match a.label.as_str() {
            ":;" => vec![Mention { service: "ACARS", mhz: acars_retune(&a.text), usage: "retune", ..Mention::default() }],
            "SQ" => squitter_vdl2(&a.text),
            _ => Vec::new(),
        },
        MessageBody::Vdl2 { details: d, .. } => d["params"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|p| {
                let list = p["freq_support"].as_array().into_iter().flatten();
                let stations = list.map(|e| (&e["freq_mhz"], "station", &e["gs_addr"]));
                stations.chain([(&p["freq_mhz"], "retune", &d["src"]["addr"])])
            })
            .map(|(mhz, usage, station)| Mention {
                service: "VDL2",
                mhz: mhz.as_f64(),
                usage,
                station: station.as_str().map(str::to_string),
                ..Mention::default()
            })
            .collect(),
        MessageBody::Hfdl { details: d, .. } => d["gs_status"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|gs| gs["freqs"].as_array().into_iter().flatten().map(move |f| (gs, f)))
            .map(|(gs, f)| Mention {
                service: "HFDL",
                mhz: f["freq"].as_f64().map(|khz| khz / 1000.0),
                usage: "in use",
                station: gs["gs_name"].as_str().map(str::to_string),
                ..Mention::default()
            })
            .collect(),
        MessageBody::Aero { kind, details: d } => {
            let ges = d["ges_id"].as_u64().map(|g| format!("{g:02X}"));
            match kind.as_str() {
                "satellite-id" => {
                    let lon = d["longitude_deg"].as_f64().map(|l| if d["longitude_dir"] == "W" { -l } else { l });
                    let satellite = d["satellite_id"].as_u64().zip(lon);
                    let psmc = |f: &str, spot: &str| Mention {
                        service: "Aero",
mhz: d[f].as_f64(),
                        usage: "start",
                        satellite,
                        spot_beam: d[spot] == true,
                        ..Mention::default()
                    };
                    vec![psmc("psmc1_mhz", "psmc1_spotbeam"), psmc("psmc2_mhz", "psmc2_spotbeam")]
                }
                "smc-channels" => d["channels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["name"] == "psmc_rx")
                    .map(|c| Mention {
                        service: "Aero",
mhz: c["mhz"].as_f64(),
                        usage: "station",
                        station: ges.clone(),
                        spot_beam: c["spotbeam"] == true,
                        ..Mention::default()
                    })
                    .collect(),
                "pr-channel-control-isu" => vec![Mention {
                    service: "Aero",
mhz: d["pd_mhz"].as_f64(),
                    usage: "working",
                    station: ges,
                    bit_rate: d["bit_rate"].as_u64(),
                    spot_beam: d["spotbeam"] == true,
                    ..Mention::default()
                }],
                "c-channel-assignment" | "call-announcement" => vec![Mention {
                    service: "Aero",
mhz: d["receive_mhz"].as_f64(),
                    usage: "voice",
                    station: ges,
                    spot_beam: d["receive_spotbeam"] == true,
                    ..Mention::default()
                }],
                _ => Vec::new(),
            }
        }
        // The station list, and the channel a terminal is sent to.
        MessageBody::StdC { details: d, .. } => d["stations"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| (s, "station"))
            .chain([(d, "assigned")])
            .map(|(s, usage)| Mention {
                service: "STD-C",
mhz: s["downlink_mhz"].as_f64(),
                usage,
                station: les(&s["sat_les"]),
                ..Mention::default()
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{AppInfo, DecodeQuality, Mode, Provenance, StationIdentity};

    fn msg(mode: Mode, mhz: f64, body: MessageBody) -> Message {
        Message {
            mode,
            timestamp: chrono::Utc::now(),
            frequency_hz: hz(mhz),
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body,
            raw: None,
            source: Provenance { station: StationIdentity::new("T"), app: AppInfo::xng(), sdr: None, channel: None },
        }
    }
    fn aero(mhz: f64, kind: &str, details: Value) -> Message {
        msg(Mode::AeroL, mhz, MessageBody::Aero { kind: kind.into(), details })
    }
    fn stdc(mhz: f64, name: &str, details: Value) -> Message {
        msg(Mode::StdC, mhz, MessageBody::StdC { name: name.into(), text: None, details })
    }
    fn state(list: &mut ChannelList, now: u64, mhz: f64) -> Value {
        list.snapshot(now).into_iter().find(|c| c["freq_hz"] == hz(mhz)).unwrap_or_default()
    }

    /// 1537.1 to 1546.7 MHz received.
    fn list() -> ChannelList {
        let session = |mode: &str, channels: Value| {
            json!({ "mode": mode, "channels": channels, "center_mhz": 1541.9, "sample_rate": 12e6 })
        };
        ChannelList::new(&[
            session("aero-l", json!([1545.02, 1545.32])),
            session("std-c", json!([1537.7])),
        ])
    }

    #[test]
    fn unverified_readings_count_but_name_nothing() {
        let session = |mode: &str, mhz: f64| json!({ "mode": mode, "channels": [mhz], "center_mhz": mhz, "sample_rate": 2e6 });
        let mut l = ChannelList::new(&[session("std-c", 1537.7), session("acars", 131.55)]);
        let mut m = stdc(1537.7, "login-ack", json!({ "downlink_mhz": 1537.1 }));
        m.decode.crc_ok = false;
        l.update(&m, 5);
        assert_eq!((state(&mut l, 5, 1537.7)["frames"].clone(), state(&mut l, 5, 1537.1)), (json!(1), Value::Null));
        m.decode.crc_ok = true;
        l.update(&m, 6);
        assert_eq!(state(&mut l, 6, 1537.1)["named"]["uses"], json!(["assigned"]));
        let mut nav = msg(Mode::AcarsPoa, 131.55, MessageBody::Navaid { kind: "vor".into(), ident: None, details: json!({}) });
        nav.decode.crc_ok = false;
        l.update(&nav, 7);
        assert_eq!(state(&mut l, 7, 131.55)["frames"], 0);
    }

    /// The scanner reports the frequency it measured, which is on no list.
    #[test]
    fn a_sonde_scan_counts_on_one_row() {
        let sonde = |mhz: f64| msg(Mode::Sonde, mhz, MessageBody::Sonde { kind: "rs41".into(), details: json!({}) });
        let session = |channels: Value| json!({ "mode": "sonde", "channels": channels, "center_mhz": 403.0, "sample_rate": 2e6 });
        let mut l = ChannelList::new(&[session(json!([]))]);
        assert_eq!(state(&mut l, 1, 403.0)["frames"], 0);
        l.update(&sonde(403.512), 2);
        l.update(&sonde(402.7), 3);
        assert_eq!(l.snapshot(3).len(), 1);
        assert_eq!((&state(&mut l, 3, 403.0)["frames"], &state(&mut l, 3, 403.0)["label"]), (&json!(2), &json!("whole band")));
        // With a channel listed, the scan row appears when it finds something else.
        let mut l = ChannelList::new(&[session(json!([402.7]))]);
        l.update(&sonde(402.7), 2);
        assert_eq!(l.snapshot(2).len(), 1);
        l.update(&sonde(403.512), 3);
        assert_eq!((&state(&mut l, 3, 402.7)["frames"], &state(&mut l, 3, 403.0)["frames"]), (&json!(1), &json!(1)));
        // Two scanners: each counts what is in its own band, even nearer the other's center.
        let scan = |mhz: f64, rate: f64| json!({ "mode": "sonde", "channels": [], "center_mhz": mhz, "sample_rate": rate });
        let mut l = ChannelList::new(&[scan(401.0, 1e6), scan(404.0, 5e6)]);
        for mhz in [400.7, 401.8, 405.5] {
            l.update(&sonde(mhz), 2);
        }
        assert_eq!((&state(&mut l, 3, 401.0)["frames"], &state(&mut l, 3, 404.0)["frames"]), (&json!(1), &json!(2)));
    }

    #[test]
    fn aero_channels_by_what_can_be_done_about_them() {
        let mut l = list();
        let sat = |id: u64, lon: f64, a: f64, b: f64| {
            json!({ "satellite_id": id, "longitude_deg": lon, "longitude_dir": "W", "psmc1_mhz": a, "psmc2_mhz": b })
        };
        let working = |mhz: f64| json!({ "ges_id": 208, "pd_mhz": mhz, "bit_rate": 10500, "spotbeam": false });
        for (kind, d) in [
            ("satellite-id", sat(0, 99.0, 1545.02, 1545.205)),
            ("satellite-id", sat(1, 54.0, 1545.015, 1545.195)),
            ("satellite-id", sat(7, 97.5, 1545.1102, 1545.1102)),
            ("satellite-id", sat(1, 54.0, 1545.3325, 1545.195)),
            ("pr-channel-control-isu", working(1545.32)),
            ("pr-channel-control-isu", working(1545.3325)),
            ("pr-channel-control-isu", working(1548.0)),
            ("pr-channel-control-isu", working(1590.0)),
            ("c-channel-assignment", json!({ "ges_id": 208, "receive_mhz": 1542.9375, "transmit_mhz": 1644.4375 })),
        ] {
            l.update(&aero(1545.02, kind, d), 1000);
        }
        for (mhz, want) in [
            (1545.02, "monitored"),
            (1545.32, "monitored"),
            (1545.205, "not-monitored"), // the other start channel of a satellite we hear
            (1545.1102, "not-monitored"), // a second network's, 1.5 degrees away
            (1545.3325, "not-monitored"), // also another satellite's start channel
            (1545.015, "other-satellite"),
            (1548.0, "out-of-band"),
            (1542.9375, "voice"),
        ] {
            assert_eq!(state(&mut l, 1000, mhz)["state"], want, "{mhz}");
        }
        assert_eq!(state(&mut l, 1000, 1590.0), Value::Null); // not an L-band downlink
        let own = state(&mut l, 1000, 1545.02);
        assert_eq!((&own["frames"], &own["seen"], &own["named"]["satellites"][0]["lon"]), (&json!(9), &json!(1000), &json!(-99.0)));
        let silent = state(&mut l, 1000, 1545.32);
        assert_eq!((&silent["frames"], &silent["seen"], &silent["named"]["stations"]), (&json!(0), &Value::Null, &json!(["D0"])));
        // The call's channel goes after an hour, the working channel after a day.
        assert_eq!(state(&mut l, 1000 + 3_601, 1542.9375), Value::Null);
        assert_eq!(state(&mut l, 1000 + 3_601, 1545.3325)["state"], "not-monitored");
        assert_eq!(state(&mut l, 1000 + 86_401, 1545.3325), Value::Null);
        assert_eq!(state(&mut l, 1000 + 86_401, 1545.02)["state"], "monitored");
    }

    #[test]
    fn std_c_stations_come_from_the_network_list() {
        let mut l = list();
        let les = |mhz: f64, name: &str| json!({ "downlink_mhz": mhz, "sat_les": { "les_name": name } });
        l.update(&stdc(1537.7, "bulletin-board", json!({ "sat_les": { "les_name": "NCS" } })), 5);
        l.update(&stdc(1537.7, "les-list", json!({ "stations": [les(1537.7, "NCS"), les(1539.525, "A")] })), 5);
        assert_eq!(state(&mut l, 5, 1537.7)["label"], "NCS");
        let a = state(&mut l, 5, 1539.525);
        assert_eq!((&a["service"], &a["state"], &a["named"]["stations"]), (&json!("STD-C"), &json!("not-monitored"), &json!(["A"])));
        // Named within a kilohertz of a programmed channel: the same one.
        let near = json!({ "stations": [{ "downlink_mhz": 1537.7004, "sat_les": { "les_name": null, "les": 40 } }] });
        l.update(&stdc(1537.7, "les-list", near), 5);
        assert_eq!(state(&mut l, 5, 1537.7)["named"]["stations"], json!(["LES 040", "NCS"]));
        assert_eq!(l.snapshot(5).iter().filter(|c| c["service"] == "STD-C").count(), 2);
    }

    /// One session per mode around `center`, 10 MS/s wide.
    fn one(mode: &str, center: f64, channels: Value) -> ChannelList {
        ChannelList::new(&[json!({ "mode": mode, "channels": channels, "center_mhz": center, "sample_rate": 10e6 })])
    }
    fn acars(label: &str, text: &str) -> Message {
        let core = json!({ "mode": "2", "label": label, "text": text, "more_to_come": false });
        msg(Mode::AcarsPoa, 131.725, MessageBody::Acars(serde_json::from_value(core).unwrap()))
    }

    #[test]
    fn acars_names_its_own_and_vdl2_channels() {
        let session = |mode: &str, channels: Value| {
            json!({ "mode": mode, "channels": channels, "center_mhz": 133.0, "sample_rate": 10e6 })
        };
        let mut l = ChannelList::new(&[session("acars", json!([131.725])), session("vdl2", json!([136.975]))]);
        for (label, text) in [
            (":;", "129350"),
            (":;", "12935"),
            (":;", "999999"),
            ("SQ", "00XS"),
            ("SQ", "02XSZZZKZZZ00000N00000WV136975/"),
            ("SQ", "02XAZZZKZZZ00000N00000WV136650,1234567-B136800-V136700/ARINC"),
            ("SQ", "02XS\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}V136100"),
            ("H1", "129125"),
        ] {
            l.update(&acars(label, text), 9);
        }
        let all: Vec<_> = l.snapshot(9).iter().map(|c| (c["service"].clone(), c["freq_hz"].clone(), c["state"].clone())).collect();
        let row = |s: &str, f: u64, st: &str| (json!(s), json!(f), json!(st));
        assert_eq!(
            all,
            [
                row("ACARS", 129_350_000, "not-monitored"),
                row("ACARS", 131_725_000, "monitored"),
                row("VDL2", 136_650_000, "not-monitored"),
                row("VDL2", 136_700_000, "not-monitored"),
                row("VDL2", 136_975_000, "monitored"),
            ]
        );
        let vdl2 = state(&mut l, 9, 136.975);
        assert_eq!((&vdl2["frames"], &vdl2["named"]["stations"]), (&json!(0), &json!(["KZZZ"])));
        assert_eq!(state(&mut l, 9, 131.725)["frames"], 8);
        // Without a VDL2 session there is no VDL2 list to add to.
        let mut l = one("acars", 131.0, json!([131.725]));
        l.update(&acars("SQ", "02XSZZZKZZZ00000N00000WV136975/"), 9);
        assert_eq!(l.snapshot(9).len(), 1);
    }

    #[test]
    fn vdl2_and_hfdl_stations_name_their_frequencies() {
        let mut l = one("vdl2", 136.0, json!([136.975]));
        let details = json!({ "src": { "addr": "2C0A55" }, "params": [
            { "id": 0x40, "freq_mhz": 136.65 },
            { "id": 0xC0, "freq_support": [{ "gs_addr": "2C0A56", "freq_mhz": 136.975 }] },
            { "id": 0x01 },
        ] });
        l.update(&msg(Mode::Vdl2, 136.975, MessageBody::Vdl2 { kind: "xid".into(), details }), 1);
        let a = state(&mut l, 1, 136.65);
        assert_eq!((&a["state"], &a["named"]["uses"], &a["named"]["stations"]), (&json!("not-monitored"), &json!(["retune"]), &json!(["2C0A55"])));
        assert_eq!(state(&mut l, 1, 136.975)["named"]["stations"], json!(["2C0A56"]));

        let mut l = one("hfdl", 11.0, json!([11.384]));
        let details = json!({ "gs_status": [
            { "gs_name": "A", "freqs": [{ "id": 0, "freq": 11384.0 }, { "id": 1, "freq": 8977.0 }] },
            { "gs_name": "B", "freqs": [{ "id": 0, "freq": 21931.0 }] },
        ] });
        l.update(&msg(Mode::Hfdl, 11.384, MessageBody::Hfdl { kind: "squitter".into(), details }), 1);
        for (mhz, want) in [(11.384, "monitored"), (8.977, "not-monitored"), (21.931, "out-of-band")] {
            assert_eq!(state(&mut l, 1, mhz)["state"], want, "{mhz}");
        }
        assert_eq!(l.snapshot(3_602).len(), 1); // what is in use changes with the time of day
    }

    #[test]
    fn messages_are_counted_on_the_channel_they_came_from() {
        let air = |mhz: f64, kind: &str| msg(Mode::Airband, mhz, MessageBody::Airband { kind: kind.into(), details: json!({}) });
        let mut l = one("airband", 133.0, json!([132.1, 133.5]));
        l.update(&air(133.5, "tx_start"), 1);
        assert_eq!((&state(&mut l, 1, 133.5)["frames"], &state(&mut l, 1, 133.5)["seen"]), (&json!(0), &json!(1)));
        l.update(&air(133.5, "tx_end"), 4);
        l.update(&air(133.5, "transcript"), 60);
        l.update(&air(134.0, "tx_end"), 60); // nobody's channel
        assert_eq!((&state(&mut l, 60, 133.5)["frames"], &state(&mut l, 60, 133.5)["seen"]), (&json!(1), &json!(4)));
        assert_eq!(state(&mut l, 60, 132.1)["frames"], 0);
        assert_eq!(state(&mut l, 60, 133.5)["label"], Value::Null);
        // Iridium messages carry the burst's own frequency, Doppler included.
        let burst = |channel: f64, mhz: f64| {
            let mut m = msg(Mode::Iridium, mhz, MessageBody::Iridium { kind: "ring-alert".into(), details: json!({}) });
            m.source.channel = Some(xng_types::ChannelInfo { index: 0, frequency_hz: hz(channel), sample_rate: 50e3 });
            m
        };
        let mut l = one("iridium", 1626.0, json!([1626.104, 1626.271]));
        l.update(&burst(1626.271, 1626.307), 1);
        let c = state(&mut l, 1, 1626.271);
        assert_eq!((&c["service"], &c["frames"], &c["label"]), (&json!("Iridium"), &json!(1), &Value::Null));
        // Wideband: one entry for the whole band.
        let mut l = one("iridium", 1622.0, json!([1622.0]));
        l.update(&burst(1622.0, 1626.27), 1);
        let c = state(&mut l, 1, 1622.0);
        assert_eq!((&c["frames"], &c["label"]), (&json!(1), &json!("whole band")));
    }

    #[test]
    fn the_radio_says_how_much_of_the_band_it_passes() {
        let mut l = ChannelList::new(&[json!({
            "mode": "hfdl", "channels": [10.0], "center_mhz": 10.0, "sample_rate": 4e6, "usable_hz": 2e6,
        })]);
        let details = json!({ "gs_status": [{ "gs_name": "A", "freqs": [{ "freq": 10900.0 }, { "freq": 11100.0 }] }] });
        l.update(&msg(Mode::Hfdl, 10.0, MessageBody::Hfdl { kind: "squitter".into(), details }), 1);
        assert_eq!(state(&mut l, 1, 10.9)["state"], "not-monitored");
        assert_eq!(state(&mut l, 1, 11.1)["state"], "out-of-band");
    }
}
