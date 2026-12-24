//! Embedded web dashboard: a live map of decoded aircraft (Mode S CPR)
//! and vessels (AIS) plus a message stream and per-mode counters —
//! the in-browser view single-mode decoders get from tar1090 or the
//! AIS-catcher viewer, here for every mode at once.
//!
//! One hand-rolled HTTP endpoint (same pattern as the Prometheus
//! exporter): `GET /` serves the embedded page, `GET /api/state`
//! serves the JSON snapshot the page polls.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use xng_types::{Message, MessageBody};

const PAGE: &str = include_str!("assets/dashboard.html");
const RECENT_CAP: usize = 4000;
/// Recent log messages sent in each snapshot (the log pane shows these).
const RECENT_SENT: usize = 2000;
/// Drop map entities not heard from in this many seconds.
const EXPIRE_S: u64 = 300;

/// Distress/emergency alerts (XM-6) linger longer than ordinary entities —
/// a 7700 squawk or a SARSAT burst is worth keeping on the alerting surface
/// well after the transmitter goes quiet.
const ALERT_EXPIRE_S: u64 = 1800;

/// Iridium ring-alert positions are split by altitude (cf. iridium-toolkit
/// live-map) via `crate::beam::classify_altitude`: a frame's geocentric
/// position is either the broadcasting satellite (~780 km) or a ground beam
/// footprint (~0 km).
/// Satellites move continuously; drop one ~2 min after it was last heard so a
/// satellite that has flown out of range (and its projected beam pattern)
/// clears promptly instead of lingering as a stale ghost. An overhead Iridium
/// satellite is heard every few seconds, so 2 min is ample margin.
const SAT_EXPIRE_S: u64 = 120;
const RING_EXPIRE_S: u64 = 300;

#[derive(Default)]
struct Dash {
    aircraft: HashMap<String, Value>,
    /// Identifier-token → master aircraft id, so one aircraft heard via
    /// several sources (ADS-B icao, ACARS tail/flight, …) coalesces into one
    /// entity. Tokens are namespaced: `ic:<HEX>`, `rg:<reg>`, `fl:<flight>`.
    ac_index: HashMap<String, String>,
    vessels: HashMap<u32, Value>,
    /// Iridium satellite positions, keyed by satellite id.
    iridium_sats: HashMap<u64, Value>,
    /// Iridium ring/beam ground footprints, keyed by "sat-beam".
    iridium_rings: HashMap<String, Value>,
    /// Iridium mobile-terminal positions (vessels/aircraft/handhelds that
    /// report their own ECEF), keyed by quantized lat/lon so a stationary
    /// terminal coalesces and a moving one leaves recent fixes.
    iridium_devices: HashMap<String, Value>,
    /// Iridium SBD terminals seen on the short-burst-data channel, keyed by
    /// IMEI — the identifiable transmitters behind the "sbd" frames (asset
    /// trackers, SATCOM modems), surfaced as entities so the activity is
    /// visible even though most carry no aircraft ACARS payload.
    iridium_terminals: HashMap<String, Value>,
    /// Position-bearing non-aircraft/vessel beacons (radiosondes, ADS-L
    /// conspicuity, COSPAS-SARSAT distress, DSC distress), keyed by "mode:id".
    beacons: HashMap<String, Value>,
    /// Rail EOT/HOT telemetry units, keyed by unit address (no position).
    trains: HashMap<String, Value>,
    /// ITC rail control radios, keyed by "role:id": base stations (with
    /// position once their beacon is heard), wayside units with their
    /// switch and signal state, and remotes (locomotives and others) seen
    /// asking for or being granted capacity.
    rail: HashMap<String, Value>,
    /// Drones from every source (Remote ID, vendor telemetry, RF and video
    /// detections), keyed by "protocol:id". Positioned ones are mapped; the
    /// rest are listed only.
    drones: HashMap<String, Value>,
    /// The entity key each transmitter ("protocol|sender") last reported
    /// under, so an entity follows its drone when the preferred ID changes.
    drone_senders: HashMap<String, String>,
    /// The receiver location fitted from Iridium ring-alert Doppler
    /// (`doppler_locate`), when one has been made.
    receiver_estimate: Option<Value>,
    /// Pager capcodes (FLEX/POCSAG), keyed by "proto:capcode" (no position).
    pagers: HashMap<String, Value>,
    /// LoRa mesh nodes (Meshtastic node number / MeshCore public key),
    /// keyed by "proto:id": name, hardware, battery, last text, position.
    mesh_nodes: HashMap<String, Value>,
    /// FANET names by address, kept apart from the beacons so a name heard
    /// before the device's first position still labels it.
    fanet_names: HashMap<String, (String, u64)>,
    /// Bluetooth devices: BLE advertisers by address and Classic piconets
    /// by LAP (or full address once an inquiry response gave it), keyed by
    /// "ble:addr" / "classic:id". No position; capped at [`BT_MAX`] because
    /// private addresses rotate.
    bt_devices: HashMap<String, Value>,
    /// VOR / localizer / glideslope channels, keyed by "kind:frequency_hz":
    /// the latest radial or DDM, ident, status and C/N0 (no position).
    navaids: HashMap<String, Value>,
    /// Time stations (WWV, DCF77, ...), keyed by "station:frequency_hz": the
    /// last time decoded, reception quality and the local clock check.
    time_stations: HashMap<String, Value>,
    /// Cross-mode distress/emergency alerting surface (XM-6): ADS-B emergency
    /// squawks + TC28, AIS-SART/MOB/EPIRB-AIS, STD-C distress EGC, DSC distress
    /// alerts, and every COSPAS-SARSAT 406 beacon, keyed by "mode:entity".
    alerts: HashMap<String, Value>,
    /// Reconstructed 48-beam pattern, projected under tracked satellites.
    beams: crate::beam::BeamReconstructor,
    /// Last unix-secs the beam pattern was persisted.
    beams_saved: u64,
    /// Programmed channels and the ones the networks name.
    channels: super::channels::ChannelList,
    /// Inmarsat Aero spot-beam maps and what identifies their network, keyed
    /// by the P channel (Hz) that sends them.
    aero_nets: BTreeMap<u64, AeroNet>,
    recent: VecDeque<Value>,
    totals: HashMap<String, u64>,
    /// Last time (unix secs) a message of each mode was seen — drives
    /// the `xng status` per-session liveness column.
    last_seen: HashMap<String, u64>,
    /// Monotonic message id — lets the page keep expansion state
    /// across poll re-renders.
    next_id: u64,
    station: String,
    started: u64,
    /// Static per-session descriptors (SDR, mode, tuning) for status.
    sessions: Vec<Value>,
    /// Aircraft from the `--beast-in` feed, in a store of their own so they
    /// stay out of the exports, message log, counts and alerts.
    remote: Option<Box<Dash>>,
    /// In the remote store: unix secs of the last expiry sweep from the feed.
    swept: u64,
    /// In the remote store: records are keyed by ICAO address alone.
    by_address: bool,
}

/// Aero maps and stations not heard for this long are dropped. An unchanged
/// map comes about twice an hour on the slowest channels.
const AERO_EXPIRE_S: u64 = 6 * 3600;

/// What one Aero P channel has said about its network.
#[derive(Default)]
struct AeroNet {
    revision: Option<u64>,
    beams: Value,
    /// When the map was last heard (unix secs).
    seen: u64,
    /// The beams each station uses, as broadcast, and when it was last heard.
    stations: BTreeMap<u64, (Value, u64)>,
    /// Longitude (degrees east) of the satellites this is a start channel of, by
    /// id, and when that was last heard. One channel can serve several; then none
    /// of them is known to be ours.
    satellites: BTreeMap<u64, (f64, u64)>,
}

/// Aero system tables for the map: the spot-beam outlines, the stations using
/// them, and which satellite this is. A satellite-id broadcast describes every
/// satellite of the system in turn; ours is the one that lists this channel.
fn aero_update(d: &mut Dash, freq_hz: u64, kind: &str, details: &Value, now: u64) {
    match kind {
        "spot-beam-map" => {
            let net = d.aero_nets.entry(freq_hz).or_default();
            // Another map can be another satellite's: learn anew whose it is.
            if net.beams.is_array() && net.beams != details["beams"] {
                net.stations.clear();
                net.satellites.clear();
            }
            net.revision = details["revision"].as_u64();
            net.beams = details["beams"].clone();
            net.seen = now;
        }
        "ges-beam-support" => {
            if let Some(ges) = details["ges_id"].as_u64() {
                let net = d.aero_nets.entry(freq_hz).or_default();
                net.stations.insert(ges, (details["spot_beams"].clone(), now));
            }
        }
        "satellite-id" => {
            let ours = ["psmc1_mhz", "psmc2_mhz"]
                .iter()
                .filter_map(|k| details[*k].as_f64())
                .any(|mhz| (mhz * 1e6 - freq_hz as f64).abs() < 1_250.0);
            if let (Some(id), Some(lon)) = (details["satellite_id"].as_u64(), details["longitude_deg"].as_f64()) {
                let east = if details["longitude_dir"] == "W" { -lon } else { lon };
                let satellites = &mut d.aero_nets.entry(freq_hz).or_default().satellites;
                if ours {
                    satellites.insert(id, (east, now));
                } else {
                    satellites.remove(&id);
                }
            }
        }
        _ => {}
    }
}

/// The spot-beam maps heard, once each: channels that send the same map are
/// listed together.
fn aero_beam_maps(d: &mut Dash, now: u64) -> Vec<Value> {
    for net in d.aero_nets.values_mut() {
        if net.beams.is_array() && net.seen + AERO_EXPIRE_S < now {
            // The next map can be another satellite's.
            net.beams = Value::Null;
            net.stations.clear();
            net.satellites.clear();
        }
        net.stations.retain(|_, s| s.1 + AERO_EXPIRE_S >= now);
        net.satellites.retain(|_, s| s.1 + AERO_EXPIRE_S >= now);
    }
    let mut maps: Vec<Value> = Vec::new();
    // For each map the stations' beams, as heard last on any of its channels.
    let mut stations: Vec<BTreeMap<u64, &(Value, u64)>> = Vec::new();
    for (&freq_hz, net) in d.aero_nets.iter().filter(|(_, n)| n.beams.is_array()) {
        let sat = net.satellites.first_key_value().filter(|_| net.satellites.len() == 1);
        let sat = sat.map(|(id, (lon, _))| json!({ "id": id, "lon": lon }));
        let same = maps
            .iter()
            .position(|m| m["beams"] == net.beams && (sat.is_none() || m["satellite"].is_null() || m["satellite"] == json!(sat)));
        let i = same.unwrap_or_else(|| {
            maps.push(json!({
                "revision": net.revision, "beams": net.beams, "satellite": sat, "channels_hz": [],
            }));
            stations.push(BTreeMap::new());
            maps.len() - 1
        });
        let map = &mut maps[i];
        if map["satellite"].is_null() {
            map["satellite"] = json!(sat);
        }
        map["channels_hz"].as_array_mut().unwrap().push(json!(freq_hz));
        for (id, heard) in &net.stations {
            let latest = stations[i].entry(*id).or_insert(heard);
            if heard.1 > latest.1 {
                *latest = heard;
            }
        }
    }
    for (map, stations) in maps.iter_mut().zip(stations) {
        map["stations"] = stations.into_iter().map(|(id, (beams, _))| json!({ "id": id, "beams": beams })).collect();
    }
    maps
}

impl Dash {
    fn new(station: String, sessions: Vec<Value>) -> Self {
        let channels = super::channels::ChannelList::new(&sessions);
        let mut dash = Dash { station, started: now_s(), sessions, channels, ..Dash::default() };
        // Resume the accumulated 48-beam pattern across restarts.
        dash.beams =
            crate::beam::BeamReconstructor::load(&crate::beam::BeamReconstructor::default_path());
        dash
    }
}

/// The dashboard's live picture of what's been heard — aircraft (merged
/// across ADS-B, ACARS, VDL2, HFDL, UAT …), vessels, beacons, Iridium
/// satellites/beams, pagers, trains and the cross-mode distress surface —
/// built from the message stream. The web dashboard serves it over HTTP;
/// other front ends (the desktop app) embed it directly so every UI shows
/// the same merged entities.
pub struct Dashboard(Dash);

impl Dashboard {
    /// An empty picture for `station` running `sessions` (descriptors as
    /// [`crate::engine::SessionInfo::descriptor`]).
    pub fn new(station: String, sessions: Vec<Value>) -> Self {
        Self(Dash::new(station, sessions))
    }

    /// Fold one decoded message into the picture.
    pub fn update(&mut self, msg: &Message) {
        update(&mut self.0, msg)
    }

    /// The full `/api/state` JSON document (entities + recent messages).
    pub fn state_json(&mut self) -> String {
        snapshot(&mut self.0)
    }

    /// The `/api/state` document without the recent-message log.
    pub fn entities(&mut self) -> Value {
        snapshot_value(&mut self.0, false)
    }

    /// readsb/tar1090-compatible `aircraft.json`.
    pub fn aircraft_json(&self) -> String {
        aircraft_json(&self.0, None)
    }

    /// Every positioned entity as RFC 7946 GeoJSON.
    pub fn export_geojson(&self) -> String {
        export_geojson(&self.0)
    }

    /// Every positioned entity (with trails) as GPX.
    pub fn export_gpx(&self) -> String {
        export_gpx(&self.0)
    }

    /// Every positioned entity (with trails) as KML.
    pub fn export_kml(&self) -> String {
        export_kml(&self.0)
    }
}

/// Append to the entity's position trail (decimated: only when moved
/// meaningfully; capped length).
/// Fold one navaid observation into its channel's entity: the latest radial
/// (VOR) or DDM (ILS), keeping the last ident heard while the current
/// interval has none yet.
fn navaid_update(d: &mut Dash, freq: u64, kind: &str, ident: Option<&str>, det: &Value) {
    let e = d.navaids.entry(format!("{kind}:{freq}")).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    o.insert("kind".into(), json!(kind));
    o.insert("freq_mhz".into(), json!(freq as f64 / 1e6));
    // Interval measurements are replaced, never carried over: an interval
    // without a carrier must not show the last one's radial or DDM.
    for k in ["cn0", "offset_hz", "ident_depth", "radial", "radial_std", "mod30", "mod9960", "ddm", "ddm_ua", "ddm_std", "sdm", "carriers"] {
        o.remove(k);
    }
    if let Some(id) = ident {
        o.insert("ident".into(), json!(id));
    }
    for (src, dst) in [("status", "status"), ("cn0_dbhz", "cn0"), ("carrier_offset_hz", "offset_hz"), ("ident_depth_pct", "ident_depth")] {
        if let Some(v) = det.get(src).filter(|v| !v.is_null()) {
            o.insert(dst.into(), v.clone());
        }
    }
    if let Some(v) = det.get("vor").filter(|v| !v.is_null()) {
        for (src, dst) in [("radial_deg", "radial"), ("radial_std_deg", "radial_std"), ("mod30_pct", "mod30"), ("mod9960_pct", "mod9960")] {
            if let Some(x) = v.get(src) {
                o.insert(dst.into(), x.clone());
            }
        }
    }
    if let Some(ils) = det.get("ils").and_then(Value::as_array) {
        if let Some(m) = ils.first() {
            for (src, dst) in [("ddm", "ddm"), ("ddm_ua", "ddm_ua"), ("ddm_std", "ddm_std"), ("sdm_pct", "sdm")] {
                if let Some(x) = m.get(src) {
                    o.insert(dst.into(), x.clone());
                }
            }
        }
        o.insert("carriers".into(), json!(ils.len().max(1)));
    }
    o.insert("seen".into(), json!(now_s()));
    let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(msgs + 1));
}

/// Fold one time station frame into its station's entity. Valid frames set
/// the time and clock check; unverified ones only refresh reception.
fn time_update(d: &mut Dash, freq: u64, station: &str, det: &Value) {
    let e = d.time_stations.entry(format!("{station}:{freq}")).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    o.insert("station".into(), json!(station));
    o.insert("freq_mhz".into(), json!(freq as f64 / 1e6));
    for k in ["decoder", "snr_db", "sync_strength"] {
        if let Some(v) = det.get(k).filter(|v| !v.is_null()) {
            o.insert(k.into(), v.clone());
        }
    }
    if det.get("valid").and_then(Value::as_bool) == Some(true) {
        o.insert("kind".into(), det.get("kind").cloned().unwrap_or(Value::Null));
        o.insert("utc".into(), det.get("utc").cloned().unwrap_or(Value::Null));
        for k in ["dut1_s", "clock_offset_ms", "propagation_ms", "propagation_model", "clock_reference"] {
            o.insert(k.into(), det.get(k).cloned().unwrap_or(Value::Null));
        }
        o.insert("valid_seen".into(), json!(now_s()));
        let n = o.get("frames").and_then(Value::as_u64).unwrap_or(0);
        o.insert("frames".into(), json!(n + 1));
    }
    o.insert("seen".into(), json!(now_s()));
}

/// Fold one FANET frame into the beacon list. Tracking, ground tracking and
/// service (weather station) frames place the device; names and text
/// messages attach to it. Thermals and landmarks describe places, not the
/// sender, so they stay in the message log only.
fn fanet_update(d: &mut Dash, m: &Message, kind: &str, details: &Value) {
    let Some(addr) = details.get("address").and_then(Value::as_str).map(sanitize_id) else {
        return;
    };
    let now = now_s();
    if kind == "name" {
        if let Some(n) = details.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
            d.fanet_names.insert(addr.clone(), (n.to_string(), now));
        }
    }
    let key = format!("fanet:{addr}");
    let lat = details.get("lat").and_then(Value::as_f64);
    let lon = details.get("lon").and_then(Value::as_f64);
    let placed = matches!(kind, "tracking" | "ground_tracking" | "service")
        && details.get("position_valid").is_none()
        && details.get("error").is_none();
    let fix = if placed { lat.zip(lon) } else { None };
    if fix.is_none() && !d.beacons.contains_key(&key) {
        return;
    }
    let e = d.beacons.entry(key).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    o.insert("mode".into(), json!("fanet"));
    o.insert("id".into(), json!(addr));
    if let Some((n, _)) = d.fanet_names.get(&addr) {
        o.insert("name".into(), json!(n));
    }
    for k in ["manufacturer", "device_type", "firmware_build", "icao"] {
        if let Some(v) = details.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    if kind == "message" {
        if let Some(t) = details.get("text") {
            o.insert("text".into(), t.clone());
        }
    }
    if let Some((lat, lon)) = fix {
        o.insert("kind".into(), json!(kind));
        o.insert("lat".into(), json!(lat));
        o.insert("lon".into(), json!(lon));
        match kind {
            "tracking" => {
                let num = |k: &str| details.get(k).and_then(Value::as_f64);
                // Altitude 0 is what a device without a fix height sends.
                if let Some(a) = num("alt_m").filter(|a| *a > 0.0) {
                    o.insert("alt".into(), json!(a));
                }
                if let Some(v) = num("speed_kmh") {
                    o.insert("speed_ms".into(), json!((v / 3.6 * 10.0).round() / 10.0));
                }
                for (k, dk) in [("climb_ms", "climb_ms"), ("heading_deg", "course"), ("aircraft_type", "subtype")] {
                    if let Some(v) = details.get(k) {
                        o.insert(dk.into(), v.clone());
                    }
                }
                o.remove("ground");
            }
            "ground_tracking" => {
                if let Some(v) = details.get("ground_type") {
                    o.insert("ground".into(), v.clone());
                }
                for k in ["speed_ms", "climb_ms", "course"] {
                    o.remove(k);
                }
                if details.get("distress").is_some() {
                    o.insert("distress".into(), json!(true));
                } else {
                    o.remove("distress");
                }
            }
            _ => {
                o.insert("subtype".into(), json!("ground_station"));
                let mut wx = serde_json::Map::new();
                for k in [
                    "temperature_c",
                    "wind_heading_deg",
                    "wind_speed_kmh",
                    "wind_gust_kmh",
                    "humidity_pct",
                    "pressure_hpa",
                    "battery_pct",
                ] {
                    if let Some(v) = details.get(k) {
                        wx.insert(k.into(), v.clone());
                    }
                }
                if !wx.is_empty() {
                    o.insert("weather".into(), Value::Object(wx));
                }
                if details.get("internet_gateway").and_then(Value::as_bool) == Some(true) {
                    o.insert("gateway".into(), json!(true));
                }
            }
        }
        push_trail(o, lat, lon);
    }
    if m.frequency_hz > 0 {
        o.insert("freq_hz".into(), json!(m.frequency_hz));
    }
    if let Some(snr) = m.signal.snr_db {
        o.insert("snr".into(), json!((snr as f64 * 10.0).round() / 10.0));
    }
    o.insert("seen".into(), json!(now));
    let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(msgs + 1));
}

/// Most Bluetooth devices kept at once; the longest-unseen go first.
const BT_MAX: usize = 3000;

/// Fold one BLE advertisement or Bluetooth Classic sighting into the
/// Bluetooth device table.
fn bluetooth_update(d: &mut Dash, mode: xng_types::Mode, kind: &str, details: &Value, signal: &xng_types::SignalQuality) {
    let st = |k: &str| details.get(k).and_then(Value::as_str);
    let classic = mode == xng_types::Mode::BtClassic;
    // Inquiry scans name no device.
    if classic && kind == "inquiry" {
        return;
    }
    let id = if classic { st("bd_addr").or_else(|| st("lap")) } else { st("address") };
    let Some(id) = id.map(str::to_string) else { return };
    let proto = if classic { "classic" } else { "ble" };
    if d.bt_devices.len() >= BT_MAX {
        let mut seen: Vec<u64> = d.bt_devices.values().map(|v| v["seen"].as_u64().unwrap_or(0)).collect();
        seen.sort_unstable();
        let cut = seen[seen.len() / 10];
        d.bt_devices.retain(|_, v| v["seen"].as_u64().unwrap_or(0) > cut);
    }
    // A piconet first known by LAP is re-keyed once its UAP is recovered.
    if classic && kind == "piconet" {
        // The LAP comes off the air: only a 6-hex-digit one names a key.
        let lap = st("lap").filter(|l| l.len() == 6 && l.bytes().all(|b| b.is_ascii_hexdigit()));
        if let (Some(lap), Some(_)) = (lap, st("uap")) {
            if let Some(old) = d.bt_devices.remove(&format!("classic:??:??:??:{}:{}:{}", &lap[0..2], &lap[2..4], &lap[4..6])) {
                d.bt_devices.entry(format!("{proto}:{id}")).or_insert(old);
            }
        }
    }
    let e = d.bt_devices.entry(format!("{proto}:{id}")).or_insert_with(|| json!({ "first": now_s() }));
    let o = e.as_object_mut().unwrap();
    o.insert("proto".into(), json!(proto));
    o.insert("id".into(), json!(id));
    o.insert("kind".into(), json!(kind));
    for (k, dk) in [
        ("address_type", "addr_type"),
        ("name", "name"),
        ("vendor", "vendor"),
        ("tx_power_dbm", "tx_power"),
        ("channel", "channel"),
        ("lap", "lap"),
        ("uap", "uap"),
        ("packet_type", "packet_type"),
        ("packets", "packets"),
        ("remote_id", "remote_id"),
    ] {
        if let Some(v) = details.get(k) {
            o.insert(dk.into(), v.clone());
        }
    }
    if let Some(c) = details.get("manufacturer").and_then(|m| m.get("company")) {
        o.entry("vendor").or_insert_with(|| c.clone());
    }
    if let Some(c) = details.get("appearance").and_then(|a| a.get("category")) {
        o.insert("class".into(), c.clone());
    }
    if let Some(c) = details.get("class_of_device").and_then(|a| a.get("major")) {
        o.insert("class".into(), c.clone());
    }
    // Tags and service names accumulate across advertising and scan
    // response PDUs.
    let mut merge = |key: &str, new: Vec<Value>| {
        if new.is_empty() {
            return;
        }
        let list = o.entry(key).or_insert_with(|| json!([]));
        if let Some(a) = list.as_array_mut() {
            for v in new {
                if !a.contains(&v) && a.len() < 16 {
                    a.push(v);
                }
            }
        }
    };
    merge("tags", details.get("tags").and_then(Value::as_array).cloned().unwrap_or_default());
    let services = details
        .get("services")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(details.get("service_data").and_then(Value::as_array).into_iter().flatten())
        .filter_map(|s| s.get("name").or_else(|| s.get("uuid")).cloned())
        .collect();
    merge("services", services);
    if let Some(r) = signal.rssi_db {
        o.insert("rssi".into(), json!((r as f64 * 10.0).round() / 10.0));
    }
    if let Some(r) = signal.snr_db {
        o.insert("snr".into(), json!((r as f64 * 10.0).round() / 10.0));
    }
    let n = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(n + 1));
    o.insert("seen".into(), json!(now_s()));
}

/// Fold one Meshtastic / MeshCore packet into the mesh node table. The
/// sender is the Meshtastic `from` node or, for MeshCore, the advert's public
/// key (by its first byte, the hash MeshCore paths use) or the channel
/// message's sender name.
fn mesh_update(d: &mut Dash, proto: &str, kind: &str, details: &Value) {
    let st = |k: &str| details.get(k).and_then(Value::as_str);
    let id = if proto == "meshtastic" {
        st("from").map(str::to_string)
    } else if kind == "advert" {
        st("public_key").map(|k| k.chars().take(8).collect::<String>())
    } else if let Some(name) = st("sender") {
        // Channel text names its sender; match the advert that named it
        // (an advertised node, never another provisional "~name" entry).
        d.mesh_nodes
            .values()
            .filter(|n| n.get("id").and_then(Value::as_str).is_some_and(|i| !i.starts_with('~')))
            .find(|n| n.get("proto").and_then(Value::as_str) == Some(proto) && n.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|n| n.get("id").and_then(Value::as_str).map(str::to_string))
            .or_else(|| Some(format!("~{name}")))
    } else {
        None
    };
    let Some(id) = id else { return };
    // Text heard before the sender's advert sits under "~name": fold it
    // into the advertised node.
    let provisional = if kind == "advert" && !d.mesh_nodes.contains_key(&format!("{proto}:{id}")) {
        st("name").and_then(|n| d.mesh_nodes.remove(&format!("{proto}:~{n}")))
    } else {
        None
    };
    let e = d
        .mesh_nodes
        .entry(format!("{proto}:{id}"))
        .or_insert_with(|| provisional.unwrap_or_else(|| json!({})));
    let o = e.as_object_mut().unwrap();
    o.insert("proto".into(), json!(proto));
    o.insert("id".into(), json!(id));
    for (k, dk) in [
        ("long_name", "name"),
        ("name", "name"),
        ("sender", "name"),
        ("short_name", "short"),
        ("hw_model", "hw"),
        ("node_type", "hw"),
        ("hops_away", "hops"),
        ("hops", "hops"),
        ("channel", "channel"),
    ] {
        if let Some(v) = details.get(k) {
            if dk == "name" && k == "sender" && o.contains_key("name") {
                continue;
            }
            o.insert(dk.into(), v.clone());
        }
    }
    if let Some(r) = details.get("user").and_then(|u| u.get("role")) {
        o.insert("role".into(), r.clone());
    }
    if let Some(dm) = details.get("telemetry").and_then(|t| t.get("device_metrics")) {
        for (k, dk) in [("battery_level", "batt"), ("voltage", "volts"), ("channel_utilization", "chutil")] {
            if let Some(v) = dm.get(k) {
                o.insert(dk.into(), v.clone());
            }
        }
    }
    if let Some(env) = details.get("telemetry").and_then(|t| t.get("environment_metrics")) {
        o.insert("env".into(), env.clone());
    }
    if let Some(snr) = details.get("lora").and_then(|l| l.get("snr_db")).and_then(Value::as_f64) {
        o.insert("snr".into(), json!((snr * 10.0).round() / 10.0));
    }
    if let (Some(lat), Some(lon)) = (details.get("lat").and_then(Value::as_f64), details.get("lon").and_then(Value::as_f64)) {
        o.insert("lat".into(), json!(lat));
        o.insert("lon".into(), json!(lon));
        if let Some(a) = details.get("altitude") {
            o.insert("alt".into(), a.clone());
        }
        push_trail(o, lat, lon);
    }
    if let Some(t) = st("text") {
        let t = t.trim();
        if !t.is_empty() {
            o.insert("text".into(), json!(t));
            let to = details.get("to").cloned().unwrap_or(Value::Null);
            let channel = details.get("channel").cloned().unwrap_or(Value::Null);
            let hist = o.entry("history").or_insert_with(|| json!([])).as_array_mut().unwrap();
            hist.push(json!({ "text": t, "to": to, "channel": channel, "seen": now_s() }));
            let n = hist.len();
            if n > 20 {
                hist.drain(..n - 20);
            }
        }
    }
    o.insert("last".into(), json!(kind));
    o.insert("seen".into(), json!(now_s()));
    let n = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(n + 1));
}

/// Most ITC radios kept; past this, a new one is added only if expired
/// ones can be dropped to make room (a receiver hears a few hundred).
const RAIL_MAX: usize = 5000;

/// One ITC radio's entry, created on first sight. `None` when the table
/// is full.
fn rail_entry<'a>(
    d: &'a mut Dash,
    role: &str,
    id: &str,
) -> Option<&'a mut serde_json::Map<String, Value>> {
    let key = format!("{role}:{id}");
    if d.rail.len() >= RAIL_MAX && !d.rail.contains_key(&key) {
        // Full: drop the entries that have expired (nothing else does
        // while no client asks for the state), then see if there is room.
        let cutoff = now_s().saturating_sub(EXPIRE_S);
        d.rail
            .retain(|_, e| e.get("seen").and_then(Value::as_u64).unwrap_or(0) >= cutoff);
        if d.rail.len() >= RAIL_MAX {
            return None;
        }
    }
    let o = d.rail.entry(key).or_insert_with(|| json!({})).as_object_mut().unwrap();
    o.insert("role".into(), json!(role));
    o.insert("id".into(), json!(id));
    o.insert("seen".into(), json!(now_s()));
    let n = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(n + 1));
    Some(o)
}

/// Fold an ITC (220 MHz rail control) message into the rail table: the
/// base that sent it, the wayside unit and its switch and signal state,
/// or the remotes it names.
fn itc_update(d: &mut Dash, kind: &str, details: &Value) {
    let text = |k: &str| details.get(k).and_then(Value::as_str);
    match kind {
        "beacon" | "time" | "control" => {
            let Some(id) = text("radio_id") else { return };
            // Remotes a control packet grants capacity to.
            let grants: Vec<(String, u64)> = details
                .get("grants")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|g| Some((g["radio_id"].as_str()?.to_string(), g["amount"].as_u64()?)))
                .collect();
            if let Some(o) = rail_entry(d, "base", id) {
                if let (Some(lat), Some(lon)) = (
                    details.get("latitude").and_then(Value::as_f64),
                    details.get("longitude").and_then(Value::as_f64),
                ) {
                    if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
                        o.insert("lat".into(), json!(lat));
                        o.insert("lon".into(), json!(lon));
                    }
                }
                if let Some(ch) = details.get("channel") {
                    o.insert("channel".into(), ch.clone());
                }
                if let Some(t) = text("time_utc") {
                    o.insert("utc".into(), json!(t));
                }
                // A control packet whose list could not be read has no
                // `grants`; it counts neither as busy nor as idle.
                if kind == "control" && details.get("grants").is_some() {
                    let frames = o.get("frames").and_then(Value::as_u64).unwrap_or(0) + 1;
                    let busy = o.get("busy_frames").and_then(Value::as_u64).unwrap_or(0)
                        + u64::from(!grants.is_empty());
                    o.insert("frames".into(), json!(frames));
                    o.insert("busy_frames".into(), json!(busy));
                }
            }
            for (radio, amount) in grants {
                if let Some(o) = rail_entry(d, "remote", &radio) {
                    o.insert("base".into(), json!(id));
                    o.insert("state".into(), json!(format!("granted {amount}")));
                }
            }
        }
        "wayside" | "wayside_response" => {
            let Some(id) = text("wayside") else { return };
            let Some(o) = rail_entry(d, "wayside", id) else { return };
            for (k, dk) in [("railroad_mark", "railroad"), ("unit_name", "name"), ("status", "status")] {
                if let Some(v) = details.get(k) {
                    o.insert(dk.into(), v.clone());
                }
            }
            // The reading belongs to this status: when a message has none
            // (the layout guess started over), the old one must not stay.
            for (k, dk) in [("summary", "state"), ("layout", "layout"), ("indications", "indications")] {
                match details.get(k) {
                    Some(v) => o.insert(dk.into(), v.clone()),
                    None => o.remove(dk),
                };
            }
            if !o.contains_key("railroad") {
                if let Some(n) = details.get("railroad") {
                    o.insert("railroad".into(), json!(n.to_string()));
                }
            }
            if details.get("changed").and_then(Value::as_bool) == Some(true) {
                o.insert("changed".into(), json!(now_s()));
            }
        }
        "unicast" | "slot_request" | "ack" | "acquisition" => {
            let (Some(tx), Some(rx)) = (text("transmitter"), text("receiver")) else { return };
            // Which end is the base is not marked in the packet; a radio
            // already known as a base is one.
            let tx_is_base = d.rail.contains_key(&format!("base:{tx}"));
            let (remote, base) = if tx_is_base { (rx, tx) } else { (tx, rx) };
            if let Some(o) = rail_entry(d, "remote", remote) {
                o.insert("base".into(), json!(base));
                if let Some(l) = text("locomotive") {
                    o.insert("name".into(), json!(l));
                }
                let what = match (kind, text("message_name")) {
                    ("unicast", Some(n)) => n.to_string(),
                    ("unicast", None) => "message".to_string(),
                    (k, _) => k.replace('_', " "),
                };
                o.insert("state".into(), json!(what));
            }
            // A radio that announces the unit it serves.
            if let (Some(radio), Some(l)) = (text("origin_radio"), text("locomotive")) {
                if radio != remote {
                    if let Some(o) = rail_entry(d, "remote", radio) {
                        o.insert("name".into(), json!(l));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Fold a [`MessageBody::Drone`] into its entity (`xng_types::drone` schema).
///
/// The entity is the running merge of every message's details: scalars and
/// arrays replace, objects merge one level deep, so identity, operator and
/// protocol-specific blocks accumulate across messages that each carry only
/// part of the picture. A source that first knows a drone only by its
/// transmitter address and later learns its real ID keeps one entity: the
/// address-keyed entry is folded into the ID-keyed one.
fn drone_update(d: &mut Dash, m: &Message, protocol: &str, kind: &str, details: &Value) {
    let Some(det) = details.as_object() else { return };
    let id = match det.get("id") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(v @ Value::Number(_)) => v.to_string(),
        _ => return,
    };
    let key = format!("{protocol}:{id}");
    // The entity this transmitter was filed under until now: by its address,
    // or by an ID it has since replaced with a better one.
    let mut earlier = Vec::new();
    if let Some(sender) = det.get("sender").and_then(Value::as_str) {
        let by_address = format!("{protocol}:{sender}");
        let previous = d.drone_senders.insert(format!("{protocol}|{sender}"), key.clone());
        for old in [Some(by_address), previous].into_iter().flatten().filter(|k| *k != key) {
            earlier.extend(d.drones.remove(&old));
        }
    }
    let now = now_s();
    let e = d.drones.entry(key).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    // Fold what was known under the old key into this entity, which may
    // already exist: it keeps its own values and gains the ones it lacks.
    for old in earlier {
        let Value::Object(old) = old else { continue };
        let msgs = old.get("msgs").and_then(Value::as_u64).unwrap_or(0) + o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
        let first = [old.get("first_seen"), o.get("first_seen")].into_iter().flatten().filter_map(Value::as_u64).min();
        for (k, v) in old {
            o.entry(k).or_insert(v);
        }
        o.insert("msgs".into(), json!(msgs));
        if let Some(first) = first {
            o.insert("first_seen".into(), json!(first));
        }
    }
    for (k, v) in det {
        match (o.get_mut(k), v) {
            (_, Value::Null) => {}
            (Some(Value::Object(have)), Value::Object(new)) => {
                for (nk, nv) in new {
                    if !nv.is_null() {
                        have.insert(nk.clone(), nv.clone());
                    }
                }
            }
            _ => {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    o.insert("id".into(), json!(id));
    o.insert("mode".into(), json!(m.mode.as_str()));
    o.insert("protocol".into(), json!(protocol));
    o.insert("kind".into(), json!(kind));
    if m.frequency_hz > 0 {
        o.insert("freq_hz".into(), json!(m.frequency_hz));
    }
    if let Some(r) = m.signal.rssi_db {
        o.insert("rssi".into(), json!(r));
    }
    if let Some(r) = m.signal.snr_db {
        o.insert("snr".into(), json!(r));
    }
    o.entry("first_seen").or_insert_with(|| json!(now));
    o.insert("seen".into(), json!(now));
    let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(msgs + 1));
    let pos = (det.get("lat").and_then(Value::as_f64), det.get("lon").and_then(Value::as_f64));
    if let (Some(lat), Some(lon)) = pos {
        o.insert("pos_seen".into(), json!(now));
        push_trail(o, lat, lon);
    }
}

/// Fold an ADS-L message into the beacon entity of its sender.
///
/// Traffic (direct or relayed by a ground station) places the aircraft on the
/// map; Status and OGN info/telemetry records add to an aircraft that has
/// already been seen, and never create a position-less marker on their own.
fn adsl_update(d: &mut Dash, m: &Message, kind: &str, details: &Value) {
    let Some(address) = details.get("address").and_then(Value::as_str) else {
        return;
    };
    let key = format!("ads-l:{address}");
    let lat = details.get("lat").and_then(Value::as_f64);
    let lon = details.get("lon").and_then(Value::as_f64);
    let is_traffic = matches!(kind, "traffic" | "traffic_uplink");
    if !d.beacons.contains_key(&key) && !(is_traffic && lat.is_some() && lon.is_some()) {
        return;
    }
    let e = d.beacons.entry(key).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    o.insert("mode".into(), json!("ads-l"));
    o.insert("id".into(), json!(address));
    let copy = |o: &mut serde_json::Map<String, Value>, to: &str, from: &str| {
        if let Some(v) = details.get(from) {
            o.insert(to.into(), v.clone());
        }
    };
    copy(o, "addr_type", "address_type");
    if is_traffic {
        if let (Some(lat), Some(lon)) = (lat, lon) {
            o.insert("lat".into(), json!(lat));
            o.insert("lon".into(), json!(lon));
            push_trail(o, lat, lon);
        }
        // Optional fields are dropped when the newest report lacks them, so
        // the card never shows a stale speed next to a fresh position.
        for (to, from) in [
            ("alt", "alt_hae_m"),
            ("speed_ms", "ground_speed_mps"),
            ("course", "track_deg"),
            ("climb_ms", "vertical_rate_mps"),
        ] {
            match details.get(from) {
                Some(v) => o.insert(to.into(), v.clone()),
                None => o.remove(to),
            };
        }
        copy(o, "category", "aircraft_category");
        copy(o, "state", "flight_state");
        copy(o, "emergency", "emergency");
        copy(o, "nic", "nic_containment");
        copy(o, "hacc", "horizontal_accuracy_bound");
        copy(o, "band", "band");
        copy(o, "relay", "relay");
        match details.get("uplink_station") {
            Some(v) => o.insert("via".into(), v.clone()),
            None => o.remove("via"),
        };
        if m.frequency_hz > 0 {
            o.insert("freq_hz".into(), json!(m.frequency_hz));
        }
        if let Some(r) = m.signal.rssi_db {
            o.insert("rssi".into(), json!(r));
        }
        if let Some(r) = m.signal.snr_db {
            o.insert("snr".into(), json!(r));
        }
    } else if kind == "status" {
        let mut st = serde_json::Map::new();
        for k in [
            "max_protocol_version",
            "m_band_receive",
            "o_band_ldr_receive",
            "o_band_hdr_receive",
            "mobile",
            "receives",
            "transmits",
            "transponder",
            "traffic_uplink_client",
            "fisb_client",
        ] {
            if let Some(v) = details.get(k) {
                st.insert(k.into(), v.clone());
            }
        }
        o.insert("status".into(), Value::Object(st));
    } else if kind == "ogn_diagnostics" {
        // Info records name the aircraft (registration, pilot, model …).
        if let (Some(k), Some(v)) = (
            details.get("info_key").and_then(Value::as_str),
            details.get("info_value").and_then(Value::as_str),
        ) {
            let info = o.entry("info").or_insert_with(|| json!({}));
            if let Some(info) = info.as_object_mut() {
                info.insert(k.into(), json!(v));
            }
        }
        copy(o, "battery_v", "battery_v");
        copy(o, "sats", "satellites");
    }
    o.insert("seen".into(), json!(now_s()));
    let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(msgs + 1));
}

/// Like [`push_trail`], but only once the point is `min_deg` from the last.
fn push_trail_spaced(o: &mut serde_json::Map<String, Value>, lat: f64, lon: f64, min_deg: f64) {
    let far = o
        .get("trail")
        .and_then(Value::as_array)
        .and_then(|a| a.last())
        .and_then(trail_lat_lon)
        .is_none_or(|(pl, po)| (pl - lat).abs().max(((po - lon + 540.0) % 360.0 - 180.0).abs()) >= min_deg);
    if far {
        push_trail(o, lat, lon);
    }
}

fn push_trail(o: &mut serde_json::Map<String, Value>, lat: f64, lon: f64) {
    let trail = o.entry("trail").or_insert_with(|| json!([]));
    let arr = trail.as_array_mut().unwrap();
    if let Some(last) = arr.last().and_then(Value::as_array) {
        let (pl, po) = (last[0].as_f64().unwrap_or(0.0), last[1].as_f64().unwrap_or(0.0));
        if (pl - lat).abs() < 1e-4 && (po - lon).abs() < 1e-4 {
            return;
        }
    }
    arr.push(json!([lat, lon]));
    if arr.len() > 60 {
        arr.remove(0);
    }
}

/// Read a `[lat, lon]` trail point (as written by [`push_trail`]) into a typed
/// `(lat, lon)` pair, or `None` if it is not a 2-element numeric array. The one
/// place the `[lat, lon]` storage convention is decoded — the three geo
/// exporters share it instead of each re-indexing the raw array.
fn trail_lat_lon(p: &Value) -> Option<(f64, f64)> {
    let a = p.as_array()?;
    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Classify a message as a cross-mode distress/emergency event (XM-6).
/// Returns `("mode:entity", entry)` — the entry is `{mode,id,kind,seen,lat?,
/// lon?}` — when the message signals distress, else `None`. Each per-mode
/// trigger reuses fields the mode already decodes (and verifies) elsewhere:
/// ADS-B emergency status / 7500-7600-7700 squawks, the AIS distress-class
/// tag, STD-C `distress` priority, the DSC distress-alert format, and every
/// COSPAS-SARSAT 406 beacon (a beacon transmitting *is* a distress event).
fn distress_alert(m: &Message) -> Option<(String, Value)> {
    if !m.decode.crc_ok {
        return None;
    }
    let mode = m.mode.as_str();
    let (id, kind, lat, lon): (String, String, Option<f64>, Option<f64>) = match &m.body {
        MessageBody::ModeS { icao: Some(icao), squawk, adsb_status, lat, lon, .. } => {
            let emergency = adsb_status
                .as_ref()
                .and_then(|s| s.get("emergency"))
                .and_then(Value::as_str)
                .filter(|x| *x != "none");
            let squawk_kind = squawk.as_deref().and_then(|s| match s {
                "7500" => Some("hijack"),
                "7600" => Some("radio-failure"),
                "7700" => Some("general-emergency"),
                _ => None,
            });
            let kind = match (emergency, squawk_kind) {
                (Some(em), _) => em.to_string(),
                (None, Some(s)) => s.to_string(),
                (None, None) => return None,
            };
            (icao.to_uppercase(), kind, *lat, *lon)
        }
        MessageBody::Ais { mmsi: Some(mmsi), details, .. } => {
            let det = details.as_ref()?;
            let dist = det.get("distress").and_then(Value::as_str)?;
            let lat = det.get("lat").and_then(Value::as_f64);
            let lon = det.get("lon").and_then(Value::as_f64);
            (mmsi.to_string(), dist.to_string(), lat, lon)
        }
        MessageBody::StdC { name, details, .. } => {
            let is_distress = details.get("priority").and_then(Value::as_str) == Some("distress")
                || name.to_lowercase().contains("distress");
            if !is_distress {
                return None;
            }
            // EGC distress is broadcast; key by any mobile/LES id, else the
            // message name so distinct distress types stay separate.
            let id = ["mmsi", "address", "mobile_id", "les_id"]
                .iter()
                .find_map(|k| details.get(*k).map(value_to_id))
                .unwrap_or_else(|| name.clone());
            (id, format!("distress: {name}"), None, None)
        }
        MessageBody::Dsc { kind, details } => {
            let is_distress = kind == "distress_alert"
                || details.get("category").and_then(Value::as_str) == Some("distress");
            if !is_distress {
                return None;
            }
            let id = details.get("from").map(value_to_id).unwrap_or_else(|| "?".into());
            let nature = details.get("nature").and_then(Value::as_str).unwrap_or("unspecified");
            (id, format!("distress: {nature}"), None, None)
        }
        // FANET ground tracking asking for medical help or calling distress.
        MessageBody::Fanet { details, .. } => {
            if details.get("distress").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            let id = details.get("address").and_then(Value::as_str).unwrap_or("?").to_string();
            let what = details.get("ground_type").and_then(Value::as_str).unwrap_or("distress");
            let lat = details.get("lat").and_then(Value::as_f64);
            let lon = details.get("lon").and_then(Value::as_f64);
            (id, format!("fanet: {}", what.replace('_', " ")), lat, lon)
        }
        // Every 406 MHz beacon transmission is, by definition, a distress event.
        MessageBody::Sarsat { details, .. } => {
            let id = details.get("hex_id").and_then(Value::as_str).unwrap_or("?").to_string();
            let proto = details.get("protocol_type").and_then(Value::as_str).unwrap_or("406");
            let pos = details.get("position");
            let lat = pos.and_then(|p| p.get("latitude")).and_then(Value::as_f64);
            let lon = pos.and_then(|p| p.get("longitude")).and_then(Value::as_f64);
            (id, format!("sarsat: {proto}"), lat, lon)
        }
        // A drone declaring an emergency (Remote ID status or self-ID).
        MessageBody::Drone { details, .. } => {
            if details.get("emergency").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            let id = details.get("id").map(value_to_id).unwrap_or_else(|| "?".into());
            let note = details.get("description").and_then(Value::as_str).filter(|t| !t.is_empty());
            let kind = note.map_or_else(|| "drone emergency".to_string(), |t| format!("drone emergency: {t}"));
            (id, kind, details.get("lat").and_then(Value::as_f64), details.get("lon").and_then(Value::as_f64))
        }
        _ => return None,
    };
    let mut e = serde_json::Map::new();
    e.insert("mode".into(), json!(mode));
    e.insert("id".into(), json!(id));
    e.insert("kind".into(), json!(kind));
    e.insert("seen".into(), json!(now_s()));
    if let Some(la) = lat {
        e.insert("lat".into(), json!(la));
    }
    if let Some(lo) = lon {
        e.insert("lon".into(), json!(lo));
    }
    Some((format!("{mode}:{id}"), Value::Object(e)))
}

/// A JSON scalar reduced to a stable id string (unquoted for strings).
fn value_to_id(v: &Value) -> String {
    v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())
}

/// Per-message aircraft identifiers. ICAO (uppercased) is the primary merge
/// key, then registration (tail), then flight number.
struct AcIds {
    icao: Option<String>,
    flight: Option<String>,
    reg: Option<String>,
}

/// Strip control + HTML-significant characters from a decoded identifier.
/// Defence in depth: these never appear in a legit ARINC/ICAO/AIS identifier,
/// and the values become the entity id / `data-*` keys on the dashboard (which
/// also escapes on output). Keeps junk from a corrupt-but-passing frame inert.
fn sanitize_id(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"' | '\'' | '&')).collect()
}

/// Authority ranking of a readsb `ac_type` (addrtype) for provenance merges,
/// following readsb's own addrtype trust order (`track.c`, where the lower
/// enum value is more trusted and bare Mode S sorts between TIS-B-ICAO and the
/// anonymous `*_other` classes). A lower-ranked frame must never overwrite a
/// higher-ranked class already recorded. This is a *total* order — every
/// distinct addrtype string has a distinct rank, so the strict `>` guard in
/// `merge_aircraft` is deterministic and cannot flip-flop between two
/// equal-rank-but-different labels for the same aircraft.
fn ac_type_rank(t: &str) -> u8 {
    match t {
        "adsb_icao" => 9,      // direct ES, real ICAO — most authoritative
        "adsb_icao_nt" => 8,   // direct ES, non-transponder, real ICAO
        "adsr_icao" => 7,      // ADS-R rebroadcast, real ICAO
        "tisb_icao" => 6,      // TIS-B, real ICAO
        "mode_s" => 5,         // bare surveillance (readsb sorts it here)
        "adsb_other" => 4,     // direct ES, anonymous / non-ICAO address
        "adsr_other" => 3,     // ADS-R, non-ICAO address
        "tisb_trackfile" => 2, // TIS-B, track-file id
        "tisb_other" => 1,     // TIS-B, non-ICAO address
        _ => 0,                // unknown / reserved
    }
}

/// Upsert an aircraft entity, coalescing across sources by ICAO > reg > flight.
/// `contrib` = the display fields this message contributes (latest-wins on the
/// merged master, recorded verbatim on the per-source row). `source` = the
/// carrier/mode label. `pos` (if any) extends the shared position trail.
fn merge_aircraft(
    d: &mut Dash,
    source: &str,
    ids: AcIds,
    contrib: serde_json::Map<String, Value>,
    pos: Option<(f64, f64)>,
) {
    // Sanitize identifiers (defence in depth) before they key the entity.
    let ids = AcIds {
        icao: ids.icao.map(|s| sanitize_id(&s)).filter(|s| !s.is_empty()),
        flight: ids.flight.map(|s| sanitize_id(&s)).filter(|s| !s.is_empty()),
        reg: ids.reg.map(|s| sanitize_id(&s)).filter(|s| !s.is_empty()),
    };
    let mut tokens: Vec<String> = Vec::new();
    if let Some(i) = &ids.icao {
        tokens.push(format!("ic:{i}"));
    }
    // In the remote store, two addresses sending one callsign or registration
    // are two aircraft.
    if let Some(r) = ids.reg.as_ref().filter(|_| !d.by_address) {
        tokens.push(format!("rg:{r}"));
    }
    if let Some(f) = ids.flight.as_ref().filter(|_| !d.by_address) {
        tokens.push(format!("fl:{f}"));
    }
    if tokens.is_empty() {
        return;
    }

    // Resolve (merging if a linking message joined separate entities).
    let mut masters: Vec<String> =
        tokens.iter().filter_map(|t| d.ac_index.get(t).cloned()).collect();
    masters.sort();
    masters.dedup();
    let master_id = match masters.len() {
        0 => ids.icao.clone().or_else(|| ids.reg.clone()).or_else(|| ids.flight.clone()).unwrap(),
        1 => masters.remove(0),
        _ => {
            // Prefer the ICAO-keyed survivor; fold the rest in, repoint index.
            let survivor = ids
                .icao
                .as_ref()
                .filter(|i| masters.iter().any(|m| m == *i))
                .cloned()
                .unwrap_or_else(|| masters[0].clone());
            for mid in masters.iter().filter(|m| **m != survivor) {
                if let Some(other) = d.aircraft.remove(mid) {
                    fold_entity(&mut d.aircraft, &survivor, other);
                }
            }
            for v in d.ac_index.values_mut() {
                if masters.contains(v) {
                    *v = survivor.clone();
                }
            }
            survivor
        }
    };
    for t in &tokens {
        d.ac_index.insert(t.clone(), master_id.clone());
    }

    let e = d.aircraft.entry(master_id.clone()).or_insert_with(|| json!({}));
    let o = e.as_object_mut().unwrap();
    o.insert("id".into(), json!(master_id));
    if let Some(i) = &ids.icao {
        o.insert("icao".into(), json!(i));
    }
    if let Some(f) = &ids.flight {
        o.insert("flight".into(), json!(f));
    }
    if let Some(r) = &ids.reg {
        o.insert("reg".into(), json!(r));
    }
    o.insert("seen".into(), json!(now_s()));
    let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    o.insert("msgs".into(), json!(msgs + 1));
    for (k, v) in &contrib {
        // Provenance never downgrades: keep the most authoritative ac_type
        // seen for this aircraft. Native ADS-B outranks an ADS-R rebroadcast,
        // which outranks TIS-B, which outranks bare Mode S surveillance — so a
        // later rebroadcast (or bare Mode S) frame can neither clobber nor
        // flip-flop a more-authoritative class already recorded. Equal-rank
        // updates still take the latest value.
        if k == "ac_type" {
            let incoming = v.as_str().map(ac_type_rank).unwrap_or(0);
            if o.get("ac_type").and_then(Value::as_str).map(ac_type_rank).is_some_and(|c| c > incoming)
            {
                continue;
            }
        }
        o.insert(k.clone(), v.clone());
    }
    if let Some((la, lo)) = pos {
        // `seen` is the last message; the page compares position times.
        o.insert("pos_seen".into(), json!(now_s()));
        push_trail(o, la, lo);
    }

    // Per-source contribution: what THIS source provided + its own counts.
    let smap = o.entry("sources").or_insert_with(|| json!({})).as_object_mut().unwrap();
    let so = smap.entry(source.to_string()).or_insert_with(|| json!({})).as_object_mut().unwrap();
    so.insert("source".into(), json!(source));
    if let Some(i) = &ids.icao {
        so.insert("icao".into(), json!(i));
    }
    if let Some(f) = &ids.flight {
        so.insert("flight".into(), json!(f));
    }
    if let Some(r) = &ids.reg {
        so.insert("reg".into(), json!(r));
    }
    for (k, v) in &contrib {
        so.insert(k.clone(), v.clone());
    }
    let sm = so.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    so.insert("msgs".into(), json!(sm + 1));
    so.insert("seen".into(), json!(now_s()));
}

/// Fold a merged-away aircraft into the survivor: sum msgs, merge source rows,
/// adopt fields the survivor lacks (never clobbering its own identity).
fn fold_entity(aircraft: &mut HashMap<String, Value>, survivor: &str, other: Value) {
    let Some(s) = aircraft.get_mut(survivor).and_then(|v| v.as_object_mut()) else {
        return;
    };
    let Some(oo) = other.as_object() else { return };
    let add = oo.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    let cur = s.get("msgs").and_then(Value::as_u64).unwrap_or(0);
    s.insert("msgs".into(), json!(cur + add));
    if let Some(osrc) = oo.get("sources").and_then(Value::as_object) {
        let smap = s.entry("sources").or_insert_with(|| json!({})).as_object_mut().unwrap();
        for (k, v) in osrc {
            smap.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    for (k, v) in oo {
        if k == "msgs" || k == "sources" || k == "id" {
            continue;
        }
        // ac_type must not downgrade on coalescence either: keep whichever of
        // survivor/other has the more authoritative class. The generic
        // survivor-wins `or_insert_with` below would otherwise let a folded-in
        // mode_s survivor swallow an adsb_icao from `other` (the per-frame guard
        // in merge_aircraft only protects single-message updates, not folds).
        if k == "ac_type" {
            let other_rank = v.as_str().map(ac_type_rank).unwrap_or(0);
            let keep_other = match s.get("ac_type").and_then(Value::as_str) {
                Some(cur) => other_rank > ac_type_rank(cur),
                None => true,
            };
            if keep_other {
                s.insert(k.clone(), v.clone());
            }
            continue;
        }
        s.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// Iridium link-layer housekeeping that carries no user content and arrives at
/// tens of thousands of frames per session — excluded from the web log feed so
/// content frames stay visible (still counted in the per-mode totals).
fn is_link_housekeeping(m: &Message) -> bool {
    matches!(
        &m.body,
        MessageBody::Iridium { kind, .. } if matches!(kind.as_str(), "sync" | "ida" | "itl")
    )
}

fn update_remote(d: &mut Dash, m: &Message) {
    if let Some(remote) = &mut d.remote {
        remote.by_address = true;
        // `snapshot_value` expires too, but an unattended station is never
        // polled. Sweep first: a report must not renew an expired row.
        let now = now_s();
        if now.saturating_sub(remote.swept) >= 60 {
            expire_aircraft(remote, now.saturating_sub(EXPIRE_S));
            remote.swept = now;
        }
        update(remote, m);
        // Remote alerts are never shown, and nothing would expire them.
        remote.alerts.clear();
    }
}

fn update(d: &mut Dash, m: &Message) {
    let mode = m.mode.as_str().to_string();
    *d.totals.entry(mode.clone()).or_insert(0) += 1;
    d.last_seen.insert(mode.clone(), now_s());

    // Cross-mode distress/emergency surface (XM-6), independent of the
    // per-entity map layers below.
    if let Some((key, alert)) = distress_alert(m) {
        d.alerts.insert(key, alert);
    }

    // A navaid interval with no carrier is sent with crc_ok false but is not
    // a corrupt frame: it must still reach its channel, so the entry shows
    // no_signal and drops the last interval's readings.
    if !m.decode.crc_ok {
        if let MessageBody::Navaid { kind, ident, details } = &m.body {
            navaid_update(d, m.frequency_hz, kind, ident.as_deref(), details);
        }
        // An unverified time frame still shows the station is heard.
        if let MessageBody::Time { station, details } = &m.body {
            time_update(d, m.frequency_hz, station, details);
        }
    }

    d.channels.update(m, now_s());

    // Only clean (CRC-valid) frames compose map/table entities. Corrupt frames
    // still count toward totals and reach the message log, but must never plant
    // junk aircraft/vessel/satellite entities (was a live dashboard bug).
    if m.decode.crc_ok {
    match &m.body {
        MessageBody::ModeS {
            df,
            icao: Some(icao),
            callsign,
            altitude_ft,
            lat,
            lon,
            speed_kt,
            track_deg,
            squawk,
            adsb_status,
            comm_b,
            ..
        } => {
            let icao_uc = icao.to_uppercase();
            let mut c = serde_json::Map::new();
            let mut reg: Option<String> = None;
            if let Ok(hex) = u32::from_str_radix(icao, 16) {
                if let Some(co) = crate::outputs::dbinfo::icao_country(hex) {
                    c.insert("country".into(), json!(co));
                }
                if crate::outputs::dbinfo::is_military(hex) {
                    c.insert("military".into(), json!(true));
                }
                if let Some((r, t)) = crate::outputs::dbinfo::AircraftDb::lookup(hex) {
                    if !r.is_empty() {
                        reg = Some(r.to_string());
                    }
                    if !t.is_empty() {
                        c.insert("actype".into(), json!(t));
                    }
                }
            }
            for (k, v) in [
                ("alt", altitude_ft.map(|v| json!(v))),
                ("lat", lat.map(|v| json!(v))),
                ("lon", lon.map(|v| json!(v))),
                ("spd", speed_kt.map(|v| json!(v.round()))),
                ("trk", track_deg.map(|v| json!(v.round()))),
                ("squawk", squawk.as_ref().map(|v| json!(v))),
                ("adsb_version", adsb_status.as_ref().and_then(|s| s.get("version").cloned())),
                ("nacp", adsb_status.as_ref().and_then(|s| s.get("nac_p").cloned())),
                ("sil", adsb_status.as_ref().and_then(|s| s.get("sil").cloned())),
                // Remaining readsb accuracy/integrity fields (ADSB-9): velocity
                // accuracy, baro-altitude integrity, geometric VA, system design
                // assurance — all already on adsb_status from TC19/TC29/TC31.
                ("nac_v", adsb_status.as_ref().and_then(|s| s.get("nac_v").cloned())),
                ("nic_baro", adsb_status.as_ref().and_then(|s| s.get("nic_baro").cloned())),
                ("gva", adsb_status.as_ref().and_then(|s| s.get("gva").cloned())),
                ("sda", adsb_status.as_ref().and_then(|s| s.get("sda").cloned())),
                // TC29 target-state selected altitude; BDS 4,4 wind/temp.
                ("sel_alt", adsb_status.as_ref().and_then(|s| s.get("selected_altitude").cloned())),
                ("wind_kt", comm_b.as_ref().and_then(|s| s.get("wind_speed").cloned())),
                ("oat_c", comm_b.as_ref().and_then(|s| s.get("static_air_temperature").cloned())),
            ] {
                if let Some(v) = v {
                    c.insert(k.into(), v);
                }
            }
            // Sticky map flags: non-"none" emergency, ACAS RA (BDS 3,0 / TC28).
            if let Some(em) = adsb_status
                .as_ref()
                .and_then(|s| s.get("emergency"))
                .and_then(|v| v.as_str())
                .filter(|e| *e != "none")
            {
                c.insert("emergency".into(), json!(em));
            }
            if comm_b.as_ref().and_then(|s| s.get("issued_ra")).and_then(|v| v.as_bool()) == Some(true)
                || adsb_status.as_ref().and_then(|s| s.get("acas_ra")).and_then(|v| v.as_bool()) == Some(true)
            {
                c.insert("acas_ra".into(), json!(true));
            }
            // readsb-schema provenance `type`: DF18 carries a CF-derived
            // source class (oracle-validated `df18_cf_class`); native ES is
            // adsb_icao; bare Mode S surveillance is mode_s. Do NOT emit
            // "mlat" — this is a passive single receiver.
            let ac_type = adsb_status
                .as_ref()
                .and_then(|s| s.get("source_addr_type"))
                .and_then(|v| v.as_str())
                .map(|k| match k {
                    "icao_nt" => "adsb_icao_nt",
                    "non_icao" => "adsb_other",
                    "tisb_icao" => "tisb_icao",
                    "tisb_non_icao" => "tisb_other",
                    "adsr_icao" => "adsr_icao",
                    // DF18 CF=4/7 reads back as "unknown" (reserved format).
                    // Don't assert native ADS-B for an unclassifiable frame —
                    // fall back to bare Mode S rather than mislabel it to
                    // tar1090/readsb as adsb_icao.
                    "unknown" => "mode_s",
                    _ => "mode_s",
                })
                .unwrap_or(match df {
                    17 | 19 => "adsb_icao",
                    _ => "mode_s",
                });
            c.insert("ac_type".into(), json!(ac_type));
            let flight = callsign.as_ref().map(|x| x.trim().to_uppercase()).filter(|s| !s.is_empty());
            let pos = match (lat, lon) {
                (Some(la), Some(lo)) => Some((*la, *lo)),
                _ => None,
            };
            merge_aircraft(d, "adsb", AcIds { icao: Some(icao_uc), flight, reg }, c, pos);
        }
        MessageBody::Ais { mmsi: Some(mmsi), details: Some(det), msg_type, .. } => {
            let e = d.vessels.entry(*mmsi).or_insert_with(|| json!({}));
            let o = e.as_object_mut().unwrap();
            o.insert("mmsi".into(), json!(mmsi));
            o.insert("seen".into(), json!(now_s()));
            if !o.contains_key("country") {
                if let Some(c) = crate::outputs::dbinfo::mid_country(*mmsi) {
                    o.insert("country".into(), json!(c));
                }
            }
            if let (Some(la), Some(lo_)) = (
                det.get("lat").and_then(Value::as_f64),
                det.get("lon").and_then(Value::as_f64),
            ) {
                push_trail(o, la, lo_);
            }
            if let Some(t) = msg_type {
                o.insert("type".into(), json!(t));
            }
            // Ship type (ITU-R M.1371 code, types 5/19/21/24) — sticky:
            // it arrives on static reports, the map marker is keyed to
            // it, and position reports must not clear it.
            if let Some(st) = det.get("ship_type").and_then(Value::as_u64) {
                if st != 0 {
                    o.insert("shiptype".into(), json!(st));
                }
            }
            // What kind of station this is, for the map icon — sticky, since
            // a ship's static and position reports alternate.
            match msg_type {
                Some(1 | 2 | 3 | 5) => {
                    o.insert("class".into(), json!("A"));
                }
                Some(18 | 19 | 24) => {
                    o.insert("class".into(), json!("B"));
                }
                Some(4 | 11) => {
                    o.insert("base_station".into(), json!(true));
                }
                Some(9) => {
                    o.insert("sar_aircraft".into(), json!(true));
                }
                Some(21) => {
                    if let Some(t) = det.get("aton_type").and_then(Value::as_u64) {
                        o.insert("aid_type".into(), json!(t));
                    }
                    if let Some(v) = det.get("virtual_aid").and_then(Value::as_bool) {
                        o.insert("virtual_aid".into(), json!(v));
                    }
                }
                _ => {}
            }
            // Length in meters (to bow + to stern), from static reports, so the
            // map can draw bigger ships bigger — sticky.
            if let (Some(bow), Some(stern)) = (
                det.get("to_bow").and_then(Value::as_u64),
                det.get("to_stern").and_then(Value::as_u64),
            ) {
                if bow + stern > 0 && bow + stern < 1000 {
                    o.insert("length".into(), json!(bow + stern));
                }
            }
            // Distress beacon (AIS-SART/MOB/EPIRB-AIS by MMSI prefix) — sticky.
            if let Some(dist) = det.get("distress") {
                o.insert("distress".into(), dist.clone());
            }
            for (k, src) in
                [("lat", "lat"), ("lon", "lon"), ("sog", "sog_kt"), ("cog", "cog_deg"), ("name", "name")]
            {
                if let Some(v) = det.get(src) {
                    o.insert(k.into(), v.clone());
                }
            }
        }
        // ACARS (from any carrier — VHF, VDL2, HFDL, Aero, or Iridium SBD):
        // surface the aircraft as an entity keyed by tail (else flight), so it
        // shows in the table even without a position. A position appears only
        // if the application layer carries one (ADS-C report).
        MessageBody::Acars(a) => {
            let reg = a.tail.clone().filter(|s| !s.is_empty());
            let mut flight = a.flight.as_ref().map(|f| f.trim().to_uppercase()).filter(|s| !s.is_empty());
            let mut c = serde_json::Map::new();
            let mut pos = None;
            // Military (AMC-style) report: the ICAO callsign (RCH4913) only
            // appears in the text — the ACARS flight id is a 2-character
            // carrier code (`MC`) — so prefer it, and surface the mission.
            let app_obj = a.app.as_ref().map(xng_acars::structured_app);
            if let Some(app) = app_obj.filter(|v| v.get("app").and_then(Value::as_str) == Some("military")) {
                c.insert("military".into(), json!(true));
                if let Some(cs) = app.get("callsign").and_then(Value::as_str) {
                    flight = Some(cs.to_uppercase());
                }
                if let Some(msn) = app.get("mission").and_then(|m| m.get("value")).and_then(Value::as_str) {
                    c.insert("mission".into(), json!(msn));
                }
                for (k, src) in [("dep", "departure"), ("arr", "arrival")] {
                    if let Some(v) = app.get(src).and_then(Value::as_str) {
                        c.insert(k.into(), json!(v));
                    }
                }
                if let Some(kind) = app.get("kind").and_then(Value::as_str) {
                    c.insert("mil_kind".into(), json!(kind));
                }
                if let (Some(lat), Some(lon)) = (
                    app.pointer("/position/latitude").and_then(Value::as_f64),
                    app.pointer("/position/longitude").and_then(Value::as_f64),
                ) {
                    pos = Some((lat, lon));
                    c.insert("lat".into(), json!(lat));
                    c.insert("lon".into(), json!(lon));
                    if let Some(alt) = app.get("altitude_ft").and_then(Value::as_i64) {
                        c.insert("alt".into(), json!(alt));
                    }
                }
            }
            if reg.is_some() || flight.is_some() {
                // A position the aircraft reported in free text (labels 20/POS,
                // 4J, H1 POS; downlinks only), overridden below by ADS-C.
                if pos.is_none() {
                    if let Some(p) = a.app.as_ref().and_then(|v| v.get("position")) {
                        if let (Some(lat), Some(lon)) = (
                            p.get("latitude").and_then(Value::as_f64),
                            p.get("longitude").and_then(Value::as_f64),
                        ) {
                            pos = Some((lat, lon));
                            c.insert("lat".into(), json!(lat));
                            c.insert("lon".into(), json!(lon));
                            c.insert("pos_source".into(), json!("text"));
                        }
                    }
                }
                // ADS-C position report from the application layer, if present.
                if let Some(app) = app_obj {
                    if app.get("app").and_then(|v| v.as_str()) == Some("adsc") {
                        // Only the basic report is where the aircraft is; the
                        // predicted-route / fixed-projection groups name points ahead.
                        for t in app
                            .get("tags")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter(|t| t.get("tag").and_then(Value::as_str) == Some("report"))
                        {
                            if let (Some(lat), Some(lon)) = (
                                t.get("lat").and_then(Value::as_f64),
                                t.get("lon").and_then(Value::as_f64),
                            ) {
                                pos = Some((lat, lon));
                                c.insert("lat".into(), json!(lat));
                                c.insert("lon".into(), json!(lon));
                                c.insert("pos_source".into(), json!("adsc"));
                                if let Some(alt) = t.get("alt_ft").and_then(Value::as_i64) {
                                    c.insert("alt".into(), json!(alt));
                                }
                            }
                        }
                    }
                }
                // The ICAO address from the aircraft database (`--aircraft-db`)
                // joins an ACARS-only aircraft to its ADS-B entity.
                let icao = reg
                    .as_deref()
                    .and_then(super::dbinfo::AircraftDb::icao_for_reg)
                    .map(|i| format!("{i:06X}"));
                // Source = the carrier mode (acars/vdl2/hfdl/aero-l/iridium), so
                // one aircraft on several carriers shows multiple source rows.
                merge_aircraft(d, &mode, AcIds { icao, flight, reg }, c, pos);
            }
        }
        // Iridium broadcast (IBC) frames say whether each beam takes new
        // connections (sv_blocking) and which user classes may acquire it;
        // the beam map greys out restricted beams.
        MessageBody::Iridium { kind, details } if kind == "broadcast" => {
            let get = |k: &str| details.get(k).and_then(Value::as_u64);
            if let (Some(sat), Some(beam), Some(blk), Some(cls)) =
                (get("sat"), get("beam"), get("sv_blocking"), get("acq_classes"))
            {
                if let (Ok(beam), Ok(cls)) = (u8::try_from(beam), u16::try_from(cls)) {
                    d.beams.access(sat, beam, blk != 0, cls, m.timestamp.timestamp_millis() as f64 / 1000.0);
                }
            }
            // Type-7 records carry the broadcasting satellite's ECEF position
            // (4 km units, as in ring alerts): a fix in every IBC frame.
            if let Some(sat) = get("sat") {
                // The first record whose position is a plausible satellite
                // (altitude on the ring alert's 6355 km convention): a
                // garbled one ahead of it must not hide a good one.
                let pos = details.get("assignments").and_then(Value::as_array).and_then(|a| {
                    a.iter().filter(|r| r["type"] == 7 && r["subtype"] == 4).find_map(|r| {
                        let ecef =
                            [r["x"].as_i64()? as f64 * 4.0, r["y"].as_i64()? as f64 * 4.0, r["z"].as_i64()? as f64 * 4.0];
                        let alt = (ecef[0] * ecef[0] + ecef[1] * ecef[1] + ecef[2] * ecef[2]).sqrt() - 6355.0;
                        matches!(crate::beam::classify_altitude(alt), crate::beam::AltClass::Satellite).then_some((ecef, alt))
                    })
                });
                if let Some((ecef, alt)) = pos {
                    {
                        d.beams.observe(sat, alt, ecef, 0, m.timestamp.timestamp_millis() as f64 / 1000.0);
                        let (lat, lon) = crate::beam::display_satellite(ecef);
                        let e = d.iridium_sats.entry(sat).or_insert_with(|| json!({}));
                        let o = e.as_object_mut().unwrap();
                        o.insert("sat".into(), json!(sat));
                        o.insert("lat".into(), json!(lat));
                        o.insert("lon".into(), json!(lon));
                        o.insert("alt".into(), json!(alt.round()));
                        o.insert("seen".into(), json!(now_s()));
                        // Keep the trail's spacing near the ring alert's (~4 s).
                        push_trail_spaced(o, lat, lon, 0.25);
                    }
                }
            }
        }
        // Iridium ring alerts carry the broadcasting satellite's geocentric
        // position; split into satellite positions (high altitude) and
        // targeted ground beam footprints (low altitude) for the map.
        MessageBody::Iridium { kind, details } if kind == "ring-alert" => {
            let (lat, lon, alt) = (
                details.get("lat").and_then(Value::as_f64),
                details.get("lon").and_then(Value::as_f64),
                details.get("alt_km").and_then(Value::as_f64),
            );
            let sat = details.get("sat").and_then(Value::as_u64);
            if let (Some(lat), Some(lon), Some(alt), Some(sat)) = (lat, lon, alt, sat) {
                let beam = details.get("beam").and_then(Value::as_u64).unwrap_or(0);
                // Feed the 48-beam projector with the raw ECEF position
                // (details carry x/y/z in units of 4 km).
                let ecef = match (
                    details.get("x").and_then(Value::as_i64),
                    details.get("y").and_then(Value::as_i64),
                    details.get("z").and_then(Value::as_i64),
                ) {
                    (Some(x), Some(y), Some(z)) => Some([x as f64 * 4.0, y as f64 * 4.0, z as f64 * 4.0]),
                    _ => None,
                };
                if let Some(ecef) = ecef {
                    let t = m.timestamp.timestamp_millis() as f64 / 1000.0;
                    d.beams.observe(sat, alt, ecef, beam as u8, t);
                    // RAI 0 (no next ring alert) or no broadcast sub-band: the
                    // beam is draining, about to be switched off (9523 firmware:
                    // not acquirable). Seen as this beam's final ring alert.
                    if let (Some(rai), Ok(b)) =
                        (details.get("ra_interval").and_then(Value::as_u64), u8::try_from(beam))
                    {
                        let no_bcch = details.get("bc_sub_band").and_then(Value::as_u64) == Some(0);
                        if !matches!(crate::beam::classify_altitude(alt), crate::beam::AltClass::Implausible) {
                            d.beams.ring_interval(sat, b, if no_bcch { 0 } else { rai }, t);
                        }
                    }
                }
                // Same altitude classifier the reconstructor uses, so a
                // garbage decode (implausible altitude) never plants a
                // phantom satellite marker or ground footprint.
                match crate::beam::classify_altitude(alt) {
                    crate::beam::AltClass::Satellite => {
                        // Map (geodetic) position; the decoded lat/lon is geocentric.
                        let (lat, lon) = ecef.map_or((lat, lon), crate::beam::display_satellite);
                        let e = d.iridium_sats.entry(sat).or_insert_with(|| json!({}));
                        let o = e.as_object_mut().unwrap();
                        o.insert("sat".into(), json!(sat));
                        o.insert("beam".into(), json!(beam));
                        o.insert("lat".into(), json!(lat));
                        o.insert("lon".into(), json!(lon));
                        o.insert("alt".into(), json!(alt.round()));
                        o.insert("seen".into(), json!(now_s()));
                        if let Some(name) = details.get("satellite") {
                            o.insert("name".into(), name.clone());
                        }
                        push_trail(o, lat, lon); // satellite ground track
                    }
                    crate::beam::AltClass::Footprint => {
                        let (lat, lon) = ecef.map_or((lat, lon), crate::beam::display_beam_centre);
                        let e =
                            d.iridium_rings.entry(format!("{sat}-{beam}")).or_insert_with(|| json!({}));
                        let o = e.as_object_mut().unwrap();
                        o.insert("sat".into(), json!(sat));
                        o.insert("beam".into(), json!(beam));
                        o.insert("lat".into(), json!(lat));
                        o.insert("lon".into(), json!(lon));
                        o.insert("seen".into(), json!(now_s()));
                    }
                    crate::beam::AltClass::Implausible => {}
                }
            }
        }
        // Mobile-terminal self-reported positions: the actual Iridium
        // customer terminals (vessels/aircraft/handhelds), distinct from the
        // ring-alert beam footprints above.
        MessageBody::Iridium { kind, details } if kind == "receiver-position" => {
            d.receiver_estimate = Some(details.clone());
        }
        MessageBody::Iridium { kind, details } if kind == "mt-position" => {
            if let (Some(lat), Some(lon)) = (
                details.get("lat").and_then(Value::as_f64),
                details.get("lon").and_then(Value::as_f64),
            ) {
                // Map (geodetic) position from the reported X/Y/Z (4 km units).
                let (lat, lon) = match (
                    details.get("x").and_then(Value::as_i64),
                    details.get("y").and_then(Value::as_i64),
                    details.get("z").and_then(Value::as_i64),
                ) {
                    (Some(x), Some(y), Some(z)) => {
                        crate::beam::display_terminal([x as f64 * 4.0, y as f64 * 4.0, z as f64 * 4.0])
                    }
                    _ => (lat, lon),
                };
                let key = format!("{lat:.2},{lon:.2}");
                let e = d.iridium_devices.entry(key).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("lat".into(), json!(lat));
                o.insert("lon".into(), json!(lon));
                o.insert("alt_km".into(), json!(details.get("alt_km").and_then(Value::as_i64).unwrap_or(0)));
                if let Some(mt) = details.get("msg_type") {
                    o.insert("msg_type".into(), mt.clone());
                }
                o.insert("seen".into(), json!(now_s()));
            }
        }
        // SBD short-burst-data: most frames are transport signaling
        // (registration, MO/MT control) rather than aircraft ACARS — a real
        // ACARS payload arrives as MessageBody::Acars above. The frames that
        // carry an IMEI identify a transmitting terminal (asset tracker,
        // SATCOM modem), so surface it as an entity to make the activity
        // visible.
        MessageBody::Iridium { kind, details } if kind == "sbd" => {
            if let Some(imei) = details.get("imei").and_then(Value::as_str) {
                let e = d.iridium_terminals.entry(imei.to_string()).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("imei".into(), json!(imei));
                o.insert("seen".into(), json!(now_s()));
                if let Some(t) = details.get("type") {
                    o.insert("type".into(), t.clone());
                }
                if let Some(mo) = details.get("momsn") {
                    o.insert("momsn".into(), mo.clone());
                }
                let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
                o.insert("msgs".into(), json!(msgs + 1));
                if let Some(txt) = details.get("payload_text").and_then(Value::as_str) {
                    if !txt.trim().is_empty() {
                        o.insert("text".into(), json!(txt));
                    }
                }
            }
        }
        MessageBody::Aero { kind, details } => aero_update(d, m.frequency_hz, kind, details, now_s()),
        // UAT 978 MHz ADS-B downlink: a real aircraft — route through the same
        // aircraft merge so it lands on the map AND coalesces with 1090 ADS-B
        // by ICAO. (FIS-B uplink "fisb" carries weather, not an entity.)
        MessageBody::Uat { kind, details } if kind == "adsb" => {
            let icao = details.get("address").and_then(Value::as_str).map(|s| s.to_uppercase());
            let flight = details
                .get("callsign")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_uppercase())
                .filter(|s| !s.is_empty());
            let mut c = serde_json::Map::new();
            if let Some(a) = super::aircraft::uat_altitude(details) {
                c.insert("alt".into(), a.clone());
            }
            if let Some(v) = details.get("ground_speed") {
                c.insert("spd".into(), v.clone());
            }
            if let Some(v) = details.get("true_track") {
                c.insert("trk".into(), v.clone());
            }
            let pos = super::aircraft::uat_position(details);
            if let Some((la, lo)) = pos {
                c.insert("lat".into(), json!(la));
                c.insert("lon".into(), json!(lo));
            }
            if icao.is_some() || flight.is_some() {
                merge_aircraft(d, "uat", AcIds { icao, flight, reg: None }, c, pos);
            }
        }
        // HFDL non-ACARS events: position-bearing HFNPDUs (performance-data /
        // frequency-data) carry an aircraft GPS fix, and the decoder back-fills
        // the ICAO from its logon cache (HFDL-3) onto both `who` and the nested
        // `position` object. Route any event with a resolved ICAO through the
        // aircraft merge so HFDL positions land on the map AND coalesce with
        // 1090/UAT ADS-B and ACARS by ICAO (XM-2.2). Uplink/pre-logon events
        // carry no resolved ICAO and are skipped.
        MessageBody::Hfdl { details, .. } => {
            let posobj = details.get("position");
            let pos = posobj.and_then(|p| {
                match (
                    p.get("lat").and_then(Value::as_f64),
                    p.get("lon").and_then(Value::as_f64),
                ) {
                    (Some(la), Some(lo)) => Some((la, lo)),
                    _ => None,
                }
            });
            let icao = posobj
                .and_then(|p| p.get("icao"))
                .or_else(|| details.get("who").and_then(|w| w.get("icao")))
                .or_else(|| details.get("icao"))
                .and_then(Value::as_str)
                .map(|s| s.to_uppercase())
                .filter(|s| s.len() == 6 && s != "000000");
            let flight = posobj
                .and_then(|p| p.get("flight"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_uppercase())
                .filter(|s| !s.is_empty());
            if let Some(icao) = icao {
                let mut c = serde_json::Map::new();
                if let Some((la, lo)) = pos {
                    c.insert("lat".into(), json!(la));
                    c.insert("lon".into(), json!(lo));
                }
                merge_aircraft(d, "hfdl", AcIds { icao: Some(icao), flight, reg: None }, c, pos);
            }
        }
        // Radiosondes: the RS41 fix is nested under `gps_pos`, so read it
        // with the same helper the feed uses (balloons never reached the map
        // while this read top-level lat/lon).
        MessageBody::Sonde { kind, details } => {
            if let Some(fix) = super::sonde_summary::sonde_fix(details) {
                let id = details
                    .get("serial")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("?")
                    .to_string();
                let e = d.beacons.entry(format!("{mode}:{id}")).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("mode".into(), json!(mode));
                o.insert("id".into(), json!(id));
                o.insert("kind".into(), json!(kind));
                o.insert("lat".into(), json!(fix.lat));
                o.insert("lon".into(), json!(fix.lon));
                let mut put = |k: &str, v: Option<Value>| {
                    if let Some(v) = v {
                        o.insert(k.into(), v);
                    }
                };
                put("alt", fix.alt_m.map(|a| json!(a)));
                put("speed_ms", fix.speed_ms.map(|v| json!(v)));
                put("course", fix.course_deg.map(|v| json!(v)));
                put("climb_ms", fix.climb_ms.map(|v| json!(v)));
                put("sats", fix.num_sv.map(|v| json!(v)));
                put("subtype", details.get("subtype").cloned());
                put("frame", details.get("frame_num").cloned());
                put("battery_v", details.get("battery_v").cloned());
                if m.frequency_hz > 0 {
                    o.insert("freq_hz".into(), json!(m.frequency_hz));
                }
                if let Some(r) = m.signal.rssi_db {
                    o.insert("rssi".into(), json!(r));
                }
                o.insert("seen".into(), json!(now_s()));
                let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
                o.insert("msgs".into(), json!(msgs + 1));
                push_trail(o, fix.lat, fix.lon);
            }
        }
        // ADS-L aircraft and drones → a beacon entity per sender address.
        MessageBody::AdsL { kind, details } => adsl_update(d, m, kind, details),
        // Other position-bearing beacons (COSPAS-SARSAT / DSC):
        // surface them on the map as their own layer (was silently dropped).
        MessageBody::Sarsat { details, .. }
        | MessageBody::Dsc { details, .. } => {
            let lat = details
                .get("lat")
                .or_else(|| details.get("latitude"))
                .and_then(Value::as_f64);
            let lon = details
                .get("lon")
                .or_else(|| details.get("longitude"))
                .and_then(Value::as_f64);
            if let (Some(lat), Some(lon)) = (lat, lon) {
                let id = ["serial", "address", "hex_id", "beacon_id", "from", "mmsi"]
                    .iter()
                    .find_map(|k| {
                        details.get(*k).map(|v| {
                            v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())
                        })
                    })
                    .unwrap_or_else(|| "?".into());
                let e = d.beacons.entry(format!("{mode}:{id}")).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("mode".into(), json!(mode));
                o.insert("id".into(), json!(id));
                o.insert("lat".into(), json!(lat));
                o.insert("lon".into(), json!(lon));
                if let Some(a) =
                    details.get("alt_m").or_else(|| details.get("altitude")).or_else(|| details.get("alt"))
                {
                    o.insert("alt".into(), a.clone());
                }
                o.insert("seen".into(), json!(now_s()));
                let msgs = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
                o.insert("msgs".into(), json!(msgs + 1));
                push_trail(o, lat, lon);
            }
        }
        // VOR / ILS → one navaid entity per channel with the latest reading.
        MessageBody::Navaid { kind, ident, details } => {
            navaid_update(d, m.frequency_hz, kind, ident.as_deref(), details);
        }
        // Time stations → one entity per station and frequency.
        MessageBody::Time { station, details } => {
            time_update(d, m.frequency_hz, station, details);
        }
        // Meshtastic / MeshCore → a mesh node entity.
        MessageBody::Meshtastic { kind, details } | MessageBody::MeshCore { kind, details } => {
            mesh_update(d, m.mode.as_str(), kind, details);
        }
        // FANET → a beacon per device once it has reported a position.
        MessageBody::Fanet { kind, details } => fanet_update(d, m, kind, details),
        // Any drone source → one drone entity per "protocol:id".
        MessageBody::Drone { protocol, kind, details } => {
            drone_update(d, m, protocol, kind, details);
        }
        // BLE advertisers and Bluetooth Classic piconets → a device entity.
        MessageBody::Bluetooth { kind, details } => {
            bluetooth_update(d, m.mode, kind, details, &m.signal);
        }
        // Rail EOT/HOT telemetry → a "train" entity keyed by unit address (no
        // GPS position — table-only). kind = eot (telemetry) | hot (command).
        MessageBody::Itc { kind, details } => itc_update(d, kind, details),
        MessageBody::Eot { kind, details } => {
            let unit = details
                .get("unit_addr")
                .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                .filter(|u| !u.is_empty());
            if let Some(unit) = unit {
                let e = d.trains.entry(unit.clone()).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("unit".into(), json!(unit));
                o.insert("kind".into(), json!(kind));
                for (k, dk) in [
                    ("pressure_psi", "pressure"),
                    ("motion", "motion"),
                    ("marker_light", "marker"),
                    ("battery_charge_used", "charge_used"),
                ] {
                    if let Some(v) = details.get(k) {
                        o.insert(dk.into(), v.clone());
                    }
                }
                o.insert("seen".into(), json!(now_s()));
                let n = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
                o.insert("msgs".into(), json!(n + 1));
            }
        }
        // FLEX / POCSAG paging → a "pager" entity keyed by proto+capcode (no
        // position). Both protocols share the dashboard's Pagers view.
        MessageBody::Flex { details, .. } | MessageBody::Pocsag { details, .. } => {
            if let Some(cap) = details.get("capcode") {
                let proto = m.mode.as_str();
                let e = d.pagers.entry(format!("{proto}:{cap}")).or_insert_with(|| json!({}));
                let o = e.as_object_mut().unwrap();
                o.insert("proto".into(), json!(proto));
                o.insert("capcode".into(), cap.clone());
                for (k, dk) in [("function", "function"), ("baud", "baud"), ("kind", "class")] {
                    if let Some(v) = details.get(k) {
                        o.insert(dk.into(), v.clone());
                    }
                }
                if let Some(t) = details.get("text").and_then(Value::as_str) {
                    let t = t.trim();
                    if !t.is_empty() {
                        o.insert("text".into(), json!(t));
                        // Per-capcode message history (newest last, capped) so a
                        // pager row can expand to show its past pages.
                        let kind = details.get("kind").cloned().unwrap_or(Value::Null);
                        let hist = o.entry("history").or_insert_with(|| json!([])).as_array_mut().unwrap();
                        hist.push(json!({ "text": t, "kind": kind, "seen": now_s() }));
                        if hist.len() > 25 {
                            hist.remove(0);
                        }
                    }
                }
                o.insert("seen".into(), json!(now_s()));
                let n = o.get("msgs").and_then(Value::as_u64).unwrap_or(0);
                o.insert("msgs".into(), json!(n + 1));
            }
        }
        _ => {}
    }
    }

    // Message stream entry: a one-line summary, plus the full decoded message
    // for the click-to-expand detail view. The high-rate Iridium link layer
    // (sync words, IDA link-access, inter-satellite ITL) is housekeeping that
    // floods the log and buries content frames (SBD/ACARS/ring-alert/MT) — it
    // still counts in the per-mode totals, but is kept out of the log feed.
    if is_link_housekeeping(m) {
        return;
    }
    let line = crate::outputs::console::format_message(m, crate::outputs::console::ConsoleFormat::Pretty);
    d.next_id += 1;
    d.recent.push_back(json!({
        "id": d.next_id,
        "t": m.timestamp.to_rfc3339(),
        "mode": mode,
        "freq": m.frequency_hz,
        "text": line,
        // An ACARS block that failed its CRC even after error correction:
        // garbled, never fed anywhere. The log hides these unless asked.
        // Other modes use crc_ok for things that are still worth reading
        // (LoRa frames sent without a payload CRC, partial NAVTEX, navaid
        // intervals with no carrier), so only ACARS is marked.
        "bad": !m.decode.crc_ok && matches!(m.body, MessageBody::Acars(_)),
        "detail": serde_json::to_value(m).unwrap_or(Value::Null),
    }));
    while d.recent.len() > RECENT_CAP {
        d.recent.pop_front();
    }
}

fn snapshot(d: &mut Dash) -> String {
    snapshot_value(d, true).to_string()
}

/// Drop aircraft not heard since `cutoff`.
fn expire_aircraft(d: &mut Dash, cutoff: u64) {
    d.aircraft.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    // Drop identifier-index entries whose master aircraft has expired.
    let live: std::collections::HashSet<String> = d.aircraft.keys().cloned().collect();
    d.ac_index.retain(|_, mid| live.contains(mid));
}

/// Expire stale entities and build the `/api/state` document. With
/// `include_messages` false the (large) recent-message log is left out —
/// embedders that stream messages separately poll only the entities.
fn snapshot_value(d: &mut Dash, include_messages: bool) -> Value {
    let cutoff = now_s().saturating_sub(EXPIRE_S);
    expire_aircraft(d, cutoff);
    if let Some(remote) = &mut d.remote {
        expire_aircraft(remote, cutoff);
    }
    d.vessels.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    let sat_cut = now_s().saturating_sub(SAT_EXPIRE_S);
    let ring_cut = now_s().saturating_sub(RING_EXPIRE_S);
    d.iridium_sats.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= sat_cut);
    d.iridium_rings.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= ring_cut);
    d.iridium_devices.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= ring_cut);
    d.iridium_terminals.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.beacons.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    // Names repeat every few minutes; keep one for a day.
    d.fanet_names.retain(|_, (_, seen)| *seen + 86_400 >= now_s());
    d.trains.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.rail.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.drones.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    let live = &d.drones;
    d.drone_senders.retain(|_, key| live.contains_key(key));
    d.pagers.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.mesh_nodes.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.bt_devices.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.navaids.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    d.time_stations.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= cutoff);
    let alert_cut = now_s().saturating_sub(ALERT_EXPIRE_S);
    d.alerts.retain(|_, v| v["seen"].as_u64().unwrap_or(0) >= alert_cut);
    // Persist the accumulated beam pattern occasionally so it survives
    // restarts and keeps refining across sessions.
    if now_s().saturating_sub(d.beams_saved) > 120 {
        d.beams.save(&crate::beam::BeamReconstructor::default_path());
        d.beams_saved = now_s();
    }
    json!({
        "station": d.station,
        "version": env!("CARGO_PKG_VERSION"),
        "started": d.started,
        "sessions": d.sessions,
        "sonde_scan": serde_json::from_str::<Value>(&crate::sonde_scan::status_json())
            .ok()
            .and_then(|v| v.get("scanners").cloned())
            .unwrap_or_else(|| json!([])),
        "fpv_scan": serde_json::from_str::<Value>(&crate::fpv_scan::status_json())
            .ok()
            .and_then(|v| v.get("detectors").cloned())
            .unwrap_or_else(|| json!([])),
        "receiver_estimate": d.receiver_estimate,
        "aircraft": d.aircraft.values().collect::<Vec<_>>(),
        "remote_aircraft": d.remote.as_ref().map(|r| r.aircraft.values().collect::<Vec<_>>()),
        "vessels": d.vessels.values().collect::<Vec<_>>(),
        "beacons": d.beacons.values().collect::<Vec<_>>(),
        "trains": d.trains.values().collect::<Vec<_>>(),
        "rail": d.rail.values().collect::<Vec<_>>(),
        "drones": d.drones.values().collect::<Vec<_>>(),
        "pagers": d.pagers.values().collect::<Vec<_>>(),
        "mesh_nodes": d.mesh_nodes.values().collect::<Vec<_>>(),
        "bt_devices": d.bt_devices.values().collect::<Vec<_>>(),
        "navaids": d.navaids.values().collect::<Vec<_>>(),
        "time_stations": d.time_stations.values().collect::<Vec<_>>(),
        "alerts": d.alerts.values().collect::<Vec<_>>(),
        "iridium_sats": d.iridium_sats.values().collect::<Vec<_>>(),
        "iridium_rings": d.iridium_rings.values().collect::<Vec<_>>(),
        "iridium_devices": d.iridium_devices.values().collect::<Vec<_>>(),
        "iridium_terminals": d.iridium_terminals.values().collect::<Vec<_>>(),
        "iridium_beam_cells": d.beams.project(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64()),
            SAT_EXPIRE_S as f64,
        ),
        "channels": d.channels.snapshot(now_s()),
        "aero_beam_maps": aero_beam_maps(d, now_s()),
        "messages": if include_messages {
            d.recent.iter().rev().take(RECENT_SENT).collect::<Vec<_>>()
        } else {
            Vec::new()
        },
        "totals": d.totals,
        "last_seen": d.last_seen,
        "now": now_s(),
    })
}

/// Parse a `since=<unix>` value from a request path's query string (ECO-4).
/// Manual scan — no URL-parse dependency. `None` when absent/unparseable.
fn query_since(path: &str) -> Option<u64> {
    query_u64(path, "since")
}

/// Parse an unsigned `<key>=<n>` value from a request path's query string.
fn query_u64(path: &str, key: &str) -> Option<u64> {
    let q = path.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
        .and_then(|v| v.parse().ok())
}

/// Most messages one `/api/messages` call returns.
const MESSAGES_PAGE_MAX: usize = 500;

/// `/api/messages?after=<id>&limit=<n>`: log entries newer than `after`,
/// oldest first, so an embedder (the Airwaves OS manager) can follow the
/// message stream with a cursor instead of re-reading the whole `/api/state`
/// log. Without `after` it returns the newest `limit` (default 100) entries.
/// `last_id` is the newest id in the log; `started` changes when xng
/// restarts, which resets the ids.
fn messages_after(d: &Dash, after: Option<u64>, limit: Option<u64>) -> String {
    let limit = (limit.unwrap_or(100) as usize).clamp(1, MESSAGES_PAGE_MAX);
    let id_of = |v: &Value| v.get("id").and_then(Value::as_u64).unwrap_or(0);
    let newer: Vec<&Value> = match after {
        Some(a) => d.recent.iter().filter(|v| id_of(v) > a).take(limit).collect(),
        None => {
            let skip = d.recent.len().saturating_sub(limit);
            d.recent.iter().skip(skip).collect()
        }
    };
    json!({
        "messages": newer,
        "last_id": d.next_id,
        "started": d.started,
        "totals": d.totals,
        "now": now_s(),
    })
    .to_string()
}

/// readsb/tar1090-compatible `aircraft.json`: every live aircraft entity that
/// has a real ICAO hex, mapped to the readsb field schema. Makes xng a
/// drop-in source for tar1090 / graphs1090 / VRS without Beast. (ECO-4)
fn aircraft_json(d: &Dash, since: Option<u64>) -> String {
    let now = now_s();
    // `?since=<unix>` (ECO-4) trims to aircraft heard at/after that absolute
    // time — tar1090's incremental-poll pattern — bounded below by the normal
    // expiry cutoff.
    let cutoff = now.saturating_sub(EXPIRE_S).max(since.unwrap_or(0));
    let messages: u64 = d.totals.values().sum();
    let copy = |o: &mut serde_json::Map<String, Value>, a: &Value, from: &str, to: &str| {
        if let Some(v) = a.get(from) {
            if !v.is_null() {
                o.insert(to.into(), v.clone());
            }
        }
    };
    let list: Vec<Value> = d
        .aircraft
        .values()
        .filter(|a| a.get("seen").and_then(Value::as_u64).unwrap_or(0) >= cutoff)
        .filter_map(|a| {
            let icao = a.get("icao").and_then(Value::as_str)?; // readsb needs a hex id
            let mut o = serde_json::Map::new();
            o.insert("hex".into(), json!(icao.to_lowercase()));
            copy(&mut o, a, "flight", "flight");
            copy(&mut o, a, "reg", "r");
            copy(&mut o, a, "actype", "t");
            copy(&mut o, a, "ac_type", "type");
            copy(&mut o, a, "alt", "alt_baro");
            copy(&mut o, a, "spd", "gs");
            copy(&mut o, a, "trk", "track");
            copy(&mut o, a, "squawk", "squawk");
            copy(&mut o, a, "nacp", "nac_p");
            copy(&mut o, a, "sil", "sil");
            copy(&mut o, a, "nac_v", "nac_v");
            copy(&mut o, a, "nic_baro", "nic_baro");
            copy(&mut o, a, "gva", "gva");
            copy(&mut o, a, "sda", "sda");
            copy(&mut o, a, "adsb_version", "version");
            copy(&mut o, a, "sel_alt", "nav_altitude_mcp");
            if a.get("lat").is_some() && a.get("lon").is_some() {
                copy(&mut o, a, "lat", "lat");
                copy(&mut o, a, "lon", "lon");
            }
            copy(&mut o, a, "msgs", "messages");
            if let Some(seen) = a.get("seen").and_then(Value::as_u64) {
                let age = now.saturating_sub(seen);
                o.insert("seen".into(), json!(age));
                if a.get("lat").is_some() {
                    o.insert("seen_pos".into(), json!(age));
                }
            }
            Some(Value::Object(o))
        })
        .collect();
    json!({ "now": now, "messages": messages, "aircraft": list }).to_string()
}

/// readsb/tar1090 `receiver.json`: version, refresh cadence, and (if a session
/// reported `receiver-pos`) the receiver location so tar1090 centers the map.
fn receiver_json(d: &Dash) -> String {
    let mut o = serde_json::Map::new();
    o.insert("version".into(), json!(format!("xng-{}", env!("CARGO_PKG_VERSION"))));
    o.insert("refresh".into(), json!(1000));
    o.insert("history".into(), json!(0));
    for s in &d.sessions {
        if let Some(rp) = s.get("receiver_pos").and_then(Value::as_array) {
            if rp.len() == 2 {
                o.insert("lat".into(), rp[0].clone());
                o.insert("lon".into(), rp[1].clone());
                break;
            }
        }
    }
    // No configured position: a settled Iridium Doppler estimate.
    if !o.contains_key("lat") {
        if let Some(e) = d.receiver_estimate.as_ref().filter(|e| e["settled"] == true) {
            o.insert("lat".into(), e["lat"].clone());
            o.insert("lon".into(), e["lon"].clone());
        }
    }
    Value::Object(o).to_string()
}

/// The position-bearing entity collections, each tagged with a kind label, for
/// the geo exporters (ECO-5). Aircraft / vessels / beacons all carry `lat`/`lon`
/// and (aircraft/beacons) a `trail` of `[lat, lon]` pairs.
fn geo_entities(d: &Dash) -> Vec<(&'static str, &Value)> {
    let mut out = Vec::new();
    for e in d.aircraft.values() {
        out.push(("aircraft", e));
    }
    for e in d.vessels.values() {
        out.push(("vessel", e));
    }
    for e in d.beacons.values() {
        out.push(("beacon", e));
    }
    for e in d.mesh_nodes.values().filter(|e| e.get("lat").is_some()) {
        out.push(("mesh", e));
    }
    for e in d.drones.values().filter(|e| e.get("lat").is_some()) {
        out.push(("drone", e));
    }
    for e in d.rail.values().filter(|e| e.get("lat").is_some()) {
        out.push(("rail", e));
    }
    // Iridium mobile-terminal positions (mt-position fixes) — IRID-6 export.
    for e in d.iridium_devices.values() {
        out.push(("iridium", e));
    }
    out
}

/// A few identifying property fields copied verbatim onto an exported feature.
const GEO_PROPS: [&str; 9] =
    ["id", "icao", "mmsi", "flight", "reg", "callsign", "alt", "mode", "name"];

/// RFC 7946 GeoJSON `FeatureCollection` of every positioned entity: a `Point`
/// for the current fix plus a `LineString` for the trail (when ≥2 points).
/// GeoJSON coordinates are `[lon, lat]`; trails are stored `[lat, lon]`.
fn export_geojson(d: &Dash) -> String {
    let mut features = Vec::new();
    for (kind, e) in geo_entities(d) {
        let mut props = serde_json::Map::new();
        props.insert("kind".into(), json!(kind));
        for k in GEO_PROPS {
            if let Some(v) = e.get(k).filter(|v| !v.is_null()) {
                props.insert(k.into(), v.clone());
            }
        }
        if let (Some(la), Some(lo)) =
            (e.get("lat").and_then(Value::as_f64), e.get("lon").and_then(Value::as_f64))
        {
            features.push(json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [lo, la] },
                "properties": props.clone(),
            }));
        }
        let coords: Vec<Value> = e
            .get("trail")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .filter_map(|p| {
                        let (la, lo) = trail_lat_lon(p)?;
                        Some(json!([lo, la])) // [lat,lon] → [lon,lat]
                    })
                    .collect()
            })
            .unwrap_or_default();
        if coords.len() > 1 {
            features.push(json!({
                "type": "Feature",
                "geometry": { "type": "LineString", "coordinates": coords },
                "properties": props,
            }));
        }
    }
    json!({ "type": "FeatureCollection", "features": features }).to_string()
}

/// Minimal XML text escape for attribute/element content.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// GPX 1.1: a `<wpt>` per entity current fix + a `<trk>` of `<trkpt>` for each
/// trail. GPX uses `lat`/`lon` *attributes* (opposite field order from
/// GeoJSON's `[lon, lat]`) — the asymmetry the trails must respect.
fn export_gpx(d: &Dash) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"xng\">\n",
    );
    for (kind, e) in geo_entities(d) {
        let name = e
            .get("flight")
            .or_else(|| e.get("name"))
            .or_else(|| e.get("id"))
            .or_else(|| e.get("icao"))
            .or_else(|| e.get("mmsi"))
            .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
            .unwrap_or_else(|| kind.to_string());
        if let (Some(la), Some(lo)) =
            (e.get("lat").and_then(Value::as_f64), e.get("lon").and_then(Value::as_f64))
        {
            s.push_str(&format!(
                "  <wpt lat=\"{la}\" lon=\"{lo}\"><name>{}</name><type>{kind}</type></wpt>\n",
                xml_escape(&name)
            ));
        }
        let pts: Vec<(f64, f64)> = e
            .get("trail")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter().filter_map(trail_lat_lon).collect()
            })
            .unwrap_or_default();
        if pts.len() > 1 {
            s.push_str(&format!("  <trk><name>{}</name><trkseg>\n", xml_escape(&name)));
            for (la, lo) in pts {
                s.push_str(&format!("    <trkpt lat=\"{la}\" lon=\"{lo}\"/>\n"));
            }
            s.push_str("  </trkseg></trk>\n");
        }
    }
    s.push_str("</gpx>\n");
    s
}

/// OGC KML 2.2: a `<Placemark>`/`<Point>` per entity fix + a `<LineString>`
/// per trail. KML `<coordinates>` are `lon,lat[,alt]` tuples (lon first, like
/// GeoJSON), space-separated within a LineString.
fn export_kml(d: &Dash) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document>\n",
    );
    for (kind, e) in geo_entities(d) {
        let name = e
            .get("flight")
            .or_else(|| e.get("name"))
            .or_else(|| e.get("id"))
            .or_else(|| e.get("icao"))
            .or_else(|| e.get("mmsi"))
            .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
            .unwrap_or_else(|| kind.to_string());
        if let (Some(la), Some(lo)) =
            (e.get("lat").and_then(Value::as_f64), e.get("lon").and_then(Value::as_f64))
        {
            s.push_str(&format!(
                "  <Placemark><name>{}</name><Point><coordinates>{lo},{la}</coordinates></Point></Placemark>\n",
                xml_escape(&name)
            ));
        }
        let coords: Vec<String> = e
            .get("trail")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .filter_map(|p| {
                        let (la, lo) = trail_lat_lon(p)?;
                        Some(format!("{lo},{la}")) // stored [lat, lon] → KML "lon,lat"
                    })
                    .collect()
            })
            .unwrap_or_default();
        if coords.len() > 1 {
            s.push_str(&format!(
                "  <Placemark><name>{} track</name><LineString><coordinates>{}</coordinates></LineString></Placemark>\n",
                xml_escape(&name),
                coords.join(" ")
            ));
        }
    }
    s.push_str("</Document></kml>\n");
    s
}

/// Serve the web dashboard on `addr`: the page, its JSON/GeoJSON/GPX/KML
/// endpoints and `/map/config.json` (what basemap `map` says to draw), fed
/// from the message bus until it closes.
pub async fn run(
    mut rx: broadcast::Receiver<Arc<Message>>,
    addr: String,
    station: String,
    sessions: Vec<Value>,
    map: crate::outputs::map::MapConfig,
    beast_in: Option<String>,
) -> std::io::Result<()> {
    let mut dash = Dash::new(station.clone(), sessions);
    // Set before the listener, so the first poll already offers the toggle.
    dash.remote = beast_in.is_some().then(Box::default);
    let state = Arc::new(Mutex::new(dash));

    // HTTP listener.
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("dashboard on http://{addr}/");
    let http_state = state.clone();
    let map_json = Arc::new(map.client_json());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let state = http_state.clone();
            let map_json = map_json.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let method = req.split_whitespace().next().unwrap_or("GET").to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let path = path.as_str();
                if path.starts_with("/airband/stream") {
                    crate::outputs::airband_web::stream(sock, path).await;
                    return;
                }
                if path.starts_with("/airband/clip") {
                    let (code, ctype, body) = crate::outputs::airband_web::clip(path);
                    let reason = match code {
                        200 => "OK",
                        404 => "Not Found",
                        _ => "Bad Request",
                    };
                    let head = format!(
                        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\
                         Cache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    return;
                }
                if path.starts_with("/video/stream") {
                    crate::outputs::video_web::stream(sock, path).await;
                    return;
                }
                if path.starts_with("/video/frame.jpg") {
                    crate::outputs::video_web::frame(sock, path).await;
                    return;
                }
                let mut status = 200u16;
                let mut extra_headers = String::new();
                let (ctype, body) = if path.starts_with("/api/sondes") {
                    let r = crate::outputs::sonde::web::route(path);
                    status = r.status;
                    for (k, v) in &r.headers {
                        extra_headers.push_str(&format!("{k}: {v}\r\n"));
                    }
                    (r.ctype, r.body)
                } else if path.starts_with("/api/airband/scan") {
                    if method == "POST" {
                        let (code, body) = crate::outputs::airband_web::scan_control(path);
                        status = code;
                        ("application/json", body)
                    } else {
                        status = 405;
                        ("application/json", "{\"ok\":false,\"error\":\"use POST\"}".to_string())
                    }
                } else if path.starts_with("/api/airband") {
                    ("application/json", crate::outputs::airband_web::state_json())
                } else if path == "/sondes" || path.starts_with("/sondes?") || path.starts_with("/sondes/") || path.starts_with("/sondes#") {
                    ("text/html; charset=utf-8", crate::outputs::sonde::web::PAGE.to_string())
                } else if path == "/airband" || path.starts_with("/airband?") || path.starts_with("/airband/") {
                    ("text/html; charset=utf-8", crate::outputs::airband_web::PAGE.to_string())
                } else if path.starts_with("/api/video") {
                    ("application/json", crate::outputs::video_web::state_json())
                } else if path == "/video" || path.starts_with("/video?") || path.starts_with("/video/") {
                    ("text/html; charset=utf-8", crate::outputs::video_web::PAGE.to_string())
                } else if path.starts_with("/api/sonde/scan") {
                    ("application/json", crate::sonde_scan::status_json())
                } else if path.starts_with("/api/fpv/scan") {
                    ("application/json", crate::fpv_scan::status_json())
                } else if path.starts_with("/api/airframes") {
                    ("application/json", crate::outputs::airframes_quic::status_json())
                } else if path.starts_with("/api/radios") {
                    ("application/json", crate::radio_stats::radios_json())
                } else if path.starts_with("/api/messages") {
                    ("application/json", messages_after(&state.lock().unwrap(), query_u64(path, "after"), query_u64(path, "limit")))
                } else if path.starts_with("/api/state") {
                    let include_messages = query_u64(path, "messages") != Some(0);
                    ("application/json", snapshot_value(&mut state.lock().unwrap(), include_messages).to_string())
                } else if path.starts_with("/data/aircraft.json") {
                    ("application/json", aircraft_json(&state.lock().unwrap(), query_since(path)))
                } else if path.starts_with("/data/receiver.json") {
                    ("application/json", receiver_json(&state.lock().unwrap()))
                } else if path.starts_with("/data/export.geojson") {
                    ("application/geo+json", export_geojson(&state.lock().unwrap()))
                } else if path.starts_with("/data/export.gpx") {
                    ("application/gpx+xml", export_gpx(&state.lock().unwrap()))
                } else if path.starts_with("/map/config.json") {
                    ("application/json", map_json.to_string())
                } else if path.starts_with("/data/export.kml") {
                    ("application/vnd.google-earth.kml+xml", export_kml(&state.lock().unwrap()))
                } else {
                    ("text/html; charset=utf-8", PAGE.to_string())
                };
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    404 => "Not Found",
                    405 => "Method Not Allowed",
                    _ => "Conflict",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\n{extra_headers}Cache-Control: no-cache, no-store, must-revalidate\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // The remote feed goes straight into the dashboard, never onto the bus.
    let remote = beast_in.map(|addr| {
        let state = state.clone();
        let sink = move |m: Message| update_remote(&mut state.lock().unwrap(), &m);
        let (idle, retry) = (Duration::from_secs(90), Duration::from_secs(5));
        tokio::spawn(crate::outputs::beast_in::run(addr, station, idle, retry, sink))
    });

    // Bus consumer.
    loop {
        match rx.recv().await {
            Ok(msg) => update(&mut state.lock().unwrap(), &msg),
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("dashboard lagged, dropped {n} messages");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    if let Some(task) = remote {
        task.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{AppInfo, DecodeQuality, Mode, Provenance, StationIdentity};

    fn ring_alert(sat: u64, alt_km: f64) -> Message {
        Message {
            mode: Mode::Iridium,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_626_270_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Iridium {
                kind: "ring-alert".into(),
                details: json!({
                    "sat": sat, "beam": 5, "lat": 40.0, "lon": -120.0,
                    "alt_km": alt_km, "satellite": "IRIDIUM 106"
                }),
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn bluetooth_devices_merge_by_address_and_rekey_on_uap() {
        let mut d = Dash::default();
        let sig = xng_types::SignalQuality { rssi_db: Some(-41.26), ..Default::default() };
        bluetooth_update(&mut d, Mode::Ble, "adv_ind", &json!({
            "address": "C4:11:22:33:44:55", "address_type": "random_static", "channel": 37,
            "manufacturer": { "company": "Apple", "company_id": 76 },
            "services": [{ "uuid": "feaa", "name": "Eddystone" }], "tags": ["beacon"],
        }), &sig);
        bluetooth_update(&mut d, Mode::Ble, "scan_rsp", &json!({
            "address": "C4:11:22:33:44:55", "address_type": "random_static", "name": "Tag", "tags": ["beacon", "tracker"],
        }), &sig);
        assert_eq!(d.bt_devices.len(), 1);
        let e = &d.bt_devices["ble:C4:11:22:33:44:55"];
        assert_eq!(e["name"], "Tag");
        assert_eq!(e["vendor"], "Apple");
        assert_eq!(e["msgs"], 2);
        assert_eq!(e["rssi"], -41.3);
        assert_eq!(e["tags"], json!(["beacon", "tracker"]));
        assert_eq!(e["services"], json!(["Eddystone"]));

        // Classic: an inquiry scan is not a device; a piconet is, and it
        // keeps its history when the UAP completes more of the address.
        bluetooth_update(&mut d, Mode::BtClassic, "inquiry", &json!({ "lap": "9E8B33" }), &sig);
        assert_eq!(d.bt_devices.len(), 1);
        bluetooth_update(&mut d, Mode::BtClassic, "piconet", &json!({ "lap": "5F2A1C", "bd_addr": "??:??:??:5F:2A:1C", "packets": 2 }), &sig);
        bluetooth_update(&mut d, Mode::BtClassic, "piconet", &json!({ "lap": "5F2A1C", "uap": "4E", "bd_addr": "??:??:4E:5F:2A:1C", "packets": 9 }), &sig);
        assert_eq!(d.bt_devices.len(), 2);
        let p = &d.bt_devices["classic:??:??:4E:5F:2A:1C"];
        assert_eq!(p["msgs"], 2);
        assert_eq!(p["uap"], "4E");
        assert_eq!(p["packets"], 9);
    }

    #[test]
    fn malformed_classic_lap_does_not_panic() {
        let mut d = Dash::default();
        let sig = xng_types::SignalQuality::default();
        for lap in ["5F", "", "\u{e9}\u{e9}\u{e9}", "5F2A1C9", "zz2A1C"] {
            bluetooth_update(&mut d, Mode::BtClassic, "piconet", &json!({ "lap": lap, "uap": "4E", "bd_addr": "??:??:4E:5F:2A:1C" }), &sig);
        }
        assert_eq!(d.bt_devices.len(), 1);
    }

    #[test]
    fn mesh_nodes_merge_by_node_and_match_meshcore_senders() {
        let mut d = Dash::default();
        let lora = json!({ "snr_db": 7.5 });
        mesh_update(&mut d, "meshtastic", "nodeinfo", &json!({ "from": "!c0ffee01", "long_name": "Router", "short_name": "RTR", "hw_model": "RAK4631", "lora": lora }));
        mesh_update(&mut d, "meshtastic", "position", &json!({ "from": "!c0ffee01", "lat": 38.6688, "lon": -120.9872 }));
        mesh_update(&mut d, "meshtastic", "device_metrics", &json!({ "from": "!c0ffee01", "telemetry": { "device_metrics": { "battery_level": 87 } } }));
        mesh_update(&mut d, "meshcore", "advert", &json!({ "public_key": "abcdef0123456789", "name": "KJ6ABC Pocket", "lat": 38.5, "lon": -121.4 }));
        mesh_update(&mut d, "meshcore", "channel_text", &json!({ "sender": "KJ6ABC Pocket", "text": "hi", "channel": "Public" }));
        mesh_update(&mut d, "meshcore", "channel_text", &json!({ "sender": "Folsom Base", "text": "copy" }));
        assert_eq!(d.mesh_nodes.len(), 3);
        let n = &d.mesh_nodes["meshtastic:!c0ffee01"];
        assert_eq!(n["name"], "Router");
        assert_eq!(n["batt"], 87);
        assert_eq!(n["snr"], 7.5);
        assert_eq!(n["msgs"], 3);
        assert_eq!(n["trail"].as_array().unwrap().len(), 1);
        let c = &d.mesh_nodes["meshcore:abcdef01"];
        assert_eq!(c["text"], "hi");
        assert_eq!(c["msgs"], 2);
        assert_eq!(d.mesh_nodes["meshcore:~Folsom Base"]["name"], "Folsom Base");
    }

    #[test]
    fn mesh_text_before_advert_folds_into_the_node() {
        let mut d = Dash::default();
        mesh_update(&mut d, "meshcore", "channel_text", &json!({ "sender": "Folsom Base", "text": "copy" }));
        mesh_update(&mut d, "meshcore", "advert", &json!({ "public_key": "fd172438aa", "name": "Folsom Base", "lat": 38.7, "lon": -121.2 }));
        assert_eq!(d.mesh_nodes.len(), 1);
        let n = &d.mesh_nodes["meshcore:fd172438"];
        assert_eq!(n["id"], "fd172438");
        assert_eq!(n["text"], "copy");
        assert_eq!(n["msgs"], 2);
        mesh_update(&mut d, "meshcore", "channel_text", &json!({ "sender": "Folsom Base", "text": "again" }));
        assert_eq!(d.mesh_nodes.len(), 1);
        assert_eq!(d.mesh_nodes["meshcore:fd172438"]["history"].as_array().unwrap().len(), 2);
        // A forged advert never touches the node.
        mesh_update(&mut d, "meshcore", "advert_bad_signature", &json!({ "public_key": "fd172438aa", "name": "Evil" }));
        assert_eq!(d.mesh_nodes["meshcore:fd172438"]["name"], "Folsom Base");
    }

    #[test]
    fn buckets_iridium_satellites_and_rings_by_altitude() {
        let mut d = Dash::default();
        update(&mut d, &ring_alert(44, 797.0)); // satellite altitude → sat
        update(&mut d, &ring_alert(77, 16.0)); // ground footprint → ring
        assert_eq!(d.iridium_sats.len(), 1);
        assert_eq!(d.iridium_rings.len(), 1);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        assert_eq!(snap["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(snap["iridium_sats"][0]["sat"], 44);
        assert_eq!(snap["iridium_sats"][0]["name"], "IRIDIUM 106");
        assert_eq!(snap["iridium_rings"][0]["sat"], 77);
        assert_eq!(snap["iridium_rings"][0]["beam"], 5);
    }

    #[test]
    fn doppler_receiver_estimate_reaches_snapshot_and_receiver_json() {
        let mut d = Dash::default();
        let est = |settled: bool| {
            iridium(
                "receiver-position",
                json!({"lat": 38.5121, "lon": -121.4931, "settled": settled, "satellites": 3,
                       "measurements": 412, "rms_hz": 21.5, "offset_hz": 1830.0}),
            )
        };
        update(&mut d, &est(false));
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        assert_eq!(snap["receiver_estimate"]["lat"], 38.5121);
        // A provisional fit is not offered as the receiver location.
        let rx: Value = serde_json::from_str(&receiver_json(&d)).unwrap();
        assert!(rx.get("lat").is_none(), "{rx}");
        update(&mut d, &est(true));
        let rx: Value = serde_json::from_str(&receiver_json(&d)).unwrap();
        assert_eq!(rx["lat"], 38.5121);
        assert_eq!(rx["lon"], -121.4931);
    }

    fn mt_position(lat: f64, lon: f64) -> Message {
        Message {
            mode: Mode::Iridium,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_622_000_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Iridium {
                kind: "mt-position".into(),
                details: json!({
                    "type": "mt-position", "msg_type": "7605",
                    "lat": lat, "lon": lon, "alt_km": 0,
                }),
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn maps_iridium_terminal_positions() {
        let mut d = Dash::default();
        update(&mut d, &mt_position(37.78, -122.50));
        update(&mut d, &mt_position(37.781, -122.501)); // same ~0.01° cell → coalesces
        update(&mut d, &mt_position(39.01, -123.79)); // distinct terminal
        assert_eq!(d.iridium_devices.len(), 2, "two distinct terminal cells");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        assert_eq!(snap["iridium_devices"].as_array().unwrap().len(), 2);
        // mt-position must NOT leak into the beam-footprint (spot beam) layer.
        assert_eq!(snap["iridium_rings"].as_array().unwrap().len(), 0);
    }

    fn iridium(kind: &str, details: Value) -> Message {
        Message {
            mode: Mode::Iridium,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_622_000_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Iridium { kind: kind.into(), details },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn aero_beam_maps_are_listed_once_with_their_satellite() {
        let mut d = Dash::default();
        let map = |rev: u64, lat: i32| {
            json!({"revision": rev, "beams": [{"beam": 1, "outline": [[lat, -102], [lat, -177], [36, -177]]}]})
        };
        let mut hear = |hz: u64, kind: &str, details: Value| {
            let mut m = iridium("x", json!({}));
            m.frequency_hz = hz;
            m.body = MessageBody::Aero { kind: kind.into(), details };
            update(&mut d, &m);
        };
        for hz in [1_545_020_000, 1_545_205_000] {
            hear(hz, "spot-beam-map", map(29, 8));
        }
        hear(1_545_020_000, "ges-beam-support", json!({"ges_id": 5, "spot_beams": [1]}));
        hear(1_545_205_000, "ges-beam-support", json!({"ges_id": 2, "spot_beams": []}));
        // Every satellite of the system is broadcast; only one is on this channel.
        let sat = |id: u64, lon: f64, mhz: f64| {
            json!({"satellite_id": id, "longitude_deg": lon, "longitude_dir": "W", "psmc1_mhz": mhz})
        };
        hear(1_545_020_000, "satellite-id", sat(3, 54.0, 1545.105));
        // The first channel is a start channel of two satellites, the second only of ours.
        hear(1_545_020_000, "satellite-id", sat(1, 15.5, 1545.02));
        hear(1_545_020_000, "satellite-id", sat(0, 99.0, 1545.02));
        hear(1_545_205_000, "satellite-id", sat(0, 99.0, 1545.205));
        hear(1_545_110_000, "spot-beam-map", map(1, 9));
        // A channel without a map adds nothing.
        hear(1_545_050_000, "ges-beam-support", json!({"ges_id": 5}));
        let snap = snapshot_value(&mut d, false);
        let maps = snap["aero_beam_maps"].as_array().unwrap();
        assert_eq!(maps.len(), 2);
        assert_eq!(maps[0]["channels_hz"], json!([1_545_020_000u64, 1_545_205_000u64]));
        assert_eq!(maps[0]["stations"], json!([{"id": 2, "beams": []}, {"id": 5, "beams": [1]}]));
        assert_eq!(maps[0]["satellite"], json!({"id": 0, "lon": -99.0}));
        assert_eq!((&maps[1]["revision"], &maps[1]["satellite"]), (&json!(1), &Value::Null));
        // Not heard for a while: gone.
        assert_eq!(aero_beam_maps(&mut d, now_s() + AERO_EXPIRE_S - 60).len(), 2);
        let later = now_s() + AERO_EXPIRE_S + 60;
        assert!(aero_beam_maps(&mut d, later).is_empty());
        // The same map again, but whose it is has to be heard again too, even
        // if the satellite was heard after the old map.
        aero_update(&mut d, 1_545_110_000, "spot-beam-map", &map(1, 9), later);
        aero_update(&mut d, 1_545_110_000, "satellite-id", &sat(7, 97.5, 1545.11), later + AERO_EXPIRE_S);
        aero_update(&mut d, 1_545_110_000, "ges-beam-support", &json!({"ges_id": 8, "spot_beams": [1]}), later + AERO_EXPIRE_S);
        let later = later + AERO_EXPIRE_S + 1;
        assert!(aero_beam_maps(&mut d, later).is_empty());
        aero_update(&mut d, 1_545_110_000, "spot-beam-map", &map(2, 12), later);
        let maps = aero_beam_maps(&mut d, later);
        assert_eq!((&maps[0]["satellite"], &maps[0]["stations"]), (&Value::Null, &json!([])));
        d.aero_nets.remove(&1_545_110_000);
        aero_update(&mut d, 1_545_020_000, "spot-beam-map", &map(29, 8), later);
        assert_eq!(aero_beam_maps(&mut d, later)[0]["satellite"], Value::Null);
        aero_update(&mut d, 1_545_020_000, "satellite-id", &sat(0, 99.0, 1545.02), later);
        // A station heard on two channels of a map: the later list counts, whichever channel it is on.
        aero_update(&mut d, 1_545_205_000, "spot-beam-map", &map(29, 8), later);
        for (hz, beam, at) in [(1_545_205_000, 1, later), (1_545_020_000, 2, later + 1), (1_545_205_000, 3, later + 2)] {
            aero_update(&mut d, hz, "ges-beam-support", &json!({"ges_id": 5, "spot_beams": [beam]}), at);
            assert_eq!(aero_beam_maps(&mut d, at)[0]["stations"], json!([{"id": 5, "beams": [beam]}]));
        }
        // Another map on the channel: neither the satellite nor the stations are known to be the same.
        assert_eq!(aero_beam_maps(&mut d, later + 2)[0]["satellite"]["id"], 0);
        aero_update(&mut d, 1_545_020_000, "spot-beam-map", &map(3, 20), later + 3);
        let maps = aero_beam_maps(&mut d, later + 3);
        assert_eq!((&maps[0]["satellite"], &maps[0]["stations"]), (&Value::Null, &json!([])));
    }

    #[test]
    fn broadcast_sv_blocking_greys_out_that_beam() {
        let mut d = Dash::default();
        // A northbound satellite: orbital ring alerts over the last 50 s.
        let now = chrono::Utc::now();
        for k in 0..=10 {
            let (lat, lon, r) = ((35.0 + 0.0663 * (5 * k) as f64).to_radians(), (10.0f64).to_radians(), 6371.0 + 795.0);
            let mut m = iridium(
                "ring-alert",
                json!({"sat": 7, "beam": 0, "alt_km": 795.0, "lat": lat.to_degrees(), "lon": lon.to_degrees(),
                       "x": (r * lat.cos() * lon.cos() / 4.0).round() as i64,
                       "y": (r * lat.cos() * lon.sin() / 4.0).round() as i64, "z": (r * lat.sin() / 4.0).round() as i64}),
            );
            m.timestamp = now - chrono::Duration::seconds(50 - 5 * k);
            update(&mut d, &m);
        }
        let ibc = |blk: u8, cls: u32| {
            iridium("broadcast", json!({"bc_type": 0, "sat": 7, "beam": 40, "sv_blocking": blk, "acq_classes": cls}))
        };
        let cell = |d: &mut Dash, b: u64| {
            let snap = snapshot_value(d, false);
            snap["iridium_beam_cells"].as_array().unwrap().iter().find(|c| c["sat"] == 7 && c["beam"] == b).unwrap().clone()
        };
        update(&mut d, &ibc(1, 65535));
        assert_eq!(cell(&mut d, 40)["blocked"], false, "one frame is not enough");
        update(&mut d, &ibc(1, 65535));
        assert_eq!(cell(&mut d, 40)["blocked"], true);
        assert_eq!(cell(&mut d, 41)["blocked"], false);
        assert!(cell(&mut d, 41).get("classes_open").is_none());
        update(&mut d, &ibc(0, 0x6C00));
        update(&mut d, &ibc(0, 0x6C00));
        let c = cell(&mut d, 40);
        assert_eq!(c["blocked"], false);
        assert_eq!(c["classes_open"], json!([10, 11, 13, 14]));
    }

    /// Offline replay: XNG_REPLAY=<capture.jsonl> cargo test --release --lib replay_capture -- --ignored --nocapture
    /// Feeds every message through `update` in order; at each ground ring
    /// alert, before feeding it, compares the dot the dashboard draws with the
    /// cell the projector gives for that sat+beam at the alert's own time.
    #[test]
    #[ignore]
    #[cfg(unix)] // compares file identities (device, inode) to protect the capture
    fn replay_capture() {
        use std::io::{BufRead, Write};
        use std::os::unix::fs::MetadataExt;
        let Ok(path) = std::env::var("XNG_REPLAY") else { return };
        let out = std::env::var("XNG_REPLAY_OUT").unwrap_or_else(|_| "/dev/null".into());
        // Open the capture first, and never write the report over it: open
        // the report without truncating, and empty it only once it is known
        // to be another file (a link of any kind to the capture is refused).
        let input = std::fs::File::open(&path).unwrap();
        let mut w = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&out)
            .unwrap();
        let om = w.metadata().unwrap();
        let im = input.metadata().unwrap();
        let same = (im.dev(), im.ino()) == (om.dev(), om.ino());
        assert!(!same, "XNG_REPLAY_OUT names the capture itself: {out}");
        if om.is_file() {
            w.set_len(0).unwrap();
        }
        // East-west difference in degrees, the short way round.
        let dlon = |a: f64, b: f64| (a - b + 540.0).rem_euclid(360.0) - 180.0;
        let mut d = Dash::default();
        let (mut n, mut pairs) = (0u64, 0u64);
        for line in std::io::BufReader::new(input).lines() {
            let Ok(m) = serde_json::from_str::<Message>(&line.unwrap()) else { continue };
            n += 1;
            if let MessageBody::Iridium { kind, details } = &m.body {
                let g = |k: &str| details.get(k).and_then(Value::as_i64);
                if let (true, Some(sat), Some(beam), Some(alt), Some(x), Some(y), Some(z)) = (
                    kind == "ring-alert",
                    g("sat"),
                    g("beam"),
                    details.get("alt_km").and_then(Value::as_f64),
                    g("x"),
                    g("y"),
                    g("z"),
                ) {
                    if matches!(crate::beam::classify_altitude(alt), crate::beam::AltClass::Footprint)
                        && (1..=48).contains(&beam)
                    {
                        let t = m.timestamp.timestamp_millis() as f64 / 1000.0;
                        let ecef = [x as f64 * 4.0, y as f64 * 4.0, z as f64 * 4.0];
                        let (dl, dn) = crate::beam::display_beam_centre(ecef);
                        let cells = d.beams.project(t, SAT_EXPIRE_S as f64);
                        if let Some(c) = cells.iter().find(|c| c.sat == sat as u64 && c.beam == beam as u8) {
                            // the satellite's heading: north if the cell pattern's
                            // beam 30 (forward) lies north of beam 47 (inner)
                            let fwd = cells.iter().find(|q| q.sat == sat as u64 && q.beam == 30).map(|q| q.lat);
                            let back = cells.iter().find(|q| q.sat == sat as u64 && q.beam == 46).map(|q| q.lat);
                            let north = matches!((fwd, back), (Some(f), Some(b)) if f > b);
                            let dn_km = (dl - c.lat) * 111.2;
                            let de_km = dlon(dn, c.lon) * 111.2 * c.lat.to_radians().cos();
                            // the same cell projected 1 s and 2 s later (a live poll's lag)
                            let later = |dt: f64| {
                                d.beams
                                    .project(t + dt, SAT_EXPIRE_S as f64)
                                    .into_iter()
                                    .find(|q| q.sat == sat as u64 && q.beam == beam as u8)
                                    .map_or((f64::NAN, f64::NAN), |q| {
                                        ((dl - q.lat) * 111.2, dlon(dn, q.lon) * 111.2 * q.lat.to_radians().cos())
                                    })
                            };
                            let (n1, e1) = later(1.0);
                            let (n2, e2) = later(2.0);
                            writeln!(w, "{t:.3}\t{sat}\t{beam}\t{}\t{dn_km:.2}\t{de_km:.2}\t{dl:.4}\t{dn:.4}\t{:.4}\t{:.4}\t{n1:.2}\t{e1:.2}\t{n2:.2}\t{e2:.2}",
                                     if north { "N" } else { "S" }, c.lat, c.lon).unwrap();
                            pairs += 1;
                        }
                    }
                }
            }
            update(&mut d, &m);
        }
        eprintln!("replayed {n} messages, {pairs} dot/cell pairs");
    }

    #[test]
    fn broadcast_position_records_track_a_satellite_without_ring_alerts() {
        let mut d = Dash::default();
        let now = chrono::Utc::now();
        // IBC frames only: a northbound satellite's type-7 position, 2 per s.
        for k in 0..=100 {
            let (lat, lon, r) = ((35.0 + 0.0663 * k as f64 * 0.5).to_radians(), (10.0f64).to_radians(), 6355.0 + 795.0);
            // The first record is garbled to (0, 0, 0): the good one after it
            // must still be used.
            let rec = |i: u8| {
                if i == 0 {
                    return json!({"type": 7, "subtype": 4, "x": 0, "y": 0, "z": 0});
                }
                json!({"type": 7, "subtype": 4, "x": (r * lat.cos() * lon.cos() / 4.0).round() as i64,
                       "y": (r * lat.cos() * lon.sin() / 4.0).round() as i64, "z": (r * lat.sin() / 4.0).round() as i64})
            };
            let mut m = iridium(
                "broadcast",
                json!({"bc_type": 0, "sat": 9, "beam": 30, "sv_blocking": 0, "acq_classes": 65535,
                       "assignments": [rec(0), rec(1)]}),
            );
            m.timestamp = now - chrono::Duration::milliseconds(50_000 - 500 * k);
            update(&mut d, &m);
        }
        let snap = snapshot_value(&mut d, false);
        let sat = snap["iridium_sats"].as_array().unwrap().iter().find(|s| s["sat"] == 9).expect("satellite marker");
        assert!((sat["lat"].as_f64().unwrap() - 38.5).abs() < 0.1, "{sat}"); // last fix, geodetic
        let trail = sat["trail"].as_array().unwrap().len();
        assert!((8..=20).contains(&trail), "trail spaced like ring alerts, got {trail} points");
        let cells = snap["iridium_beam_cells"].as_array().unwrap();
        assert_eq!(cells.iter().filter(|c| c["sat"] == 9).count(), 48, "pattern projected from IBC fixes alone");
    }

    #[test]
    fn final_ring_alert_marks_the_beam_switched_off() {
        let mut d = Dash::default();
        let now = chrono::Utc::now();
        let ira = |lat: f64, alt: f64, beam: u64, rai: u64, sb: u64, ago: i64| {
            let (la, lo, r) = (lat.to_radians(), (10.0f64).to_radians(), 6355.0 + alt);
            let mut m = iridium(
                "ring-alert",
                json!({"sat": 7, "beam": beam, "alt_km": alt, "lat": lat, "lon": 10.0, "ra_interval": rai,
                       "bc_sub_band": sb, "x": (r * la.cos() * lo.cos() / 4.0).round() as i64,
                       "y": (r * la.cos() * lo.sin() / 4.0).round() as i64, "z": (r * la.sin() / 4.0).round() as i64}),
            );
            m.timestamp = now - chrono::Duration::seconds(ago);
            m
        };
        for k in 0..=10 {
            update(&mut d, &ira(35.0 + 0.0663 * (5 * k) as f64, 795.0, 1, 48, 20, 50 - 5 * k));
        }
        let off = |d: &mut Dash, b: u64| {
            let snap = snapshot_value(d, false);
            snap["iridium_beam_cells"].as_array().unwrap().iter().find(|c| c["sat"] == 7 && c["beam"] == b).unwrap()
                ["off_for_s"]
                .as_f64()
        };
        assert_eq!(off(&mut d, 5), None);
        update(&mut d, &ira(45.0, 10.0, 5, 0, 20, 3)); // final ring alert on beam 5
        assert!(off(&mut d, 5).is_some_and(|s| (2.0..5.0).contains(&s)));
        update(&mut d, &ira(44.0, 10.0, 6, 48, 0, 1)); // no broadcast sub-band: draining too
        assert!(off(&mut d, 6).is_some());
        assert_eq!(off(&mut d, 7), None);
        update(&mut d, &ira(45.0, 10.0, 5, 48, 20, 0)); // heard again
        assert_eq!(off(&mut d, 5), None);
    }

    #[test]
    fn sbd_with_imei_surfaces_a_terminal_entity() {
        let mut d = Dash::default();
        update(&mut d, &iridium("sbd", json!({"type": "0600", "imei": "300034012295320", "momsn": 50815})));
        update(&mut d, &iridium("sbd", json!({"type": "0600", "imei": "300034012295320", "momsn": 50816})));
        // Same IMEI coalesces; msg count accrues.
        assert_eq!(d.iridium_terminals.len(), 1);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        assert_eq!(snap["iridium_terminals"][0]["imei"], "300034012295320");
        assert_eq!(snap["iridium_terminals"][0]["msgs"], 2);
        // An SBD frame with no IMEI (transport control) creates no entity.
        update(&mut d, &iridium("sbd", json!({"type": "7608", "mtmsn": 3})));
        assert_eq!(d.iridium_terminals.len(), 1);
    }

    #[test]
    fn link_housekeeping_is_kept_out_of_the_log_but_counted() {
        let mut d = Dash::default();
        update(&mut d, &iridium("sync", json!({"sync_idle": true})));
        update(&mut d, &iridium("ida", json!({"len": 2})));
        update(&mut d, &iridium("itl", json!({})));
        update(&mut d, &iridium("ring-alert", json!({"sat": 5})));
        // sync/ida/itl are housekeeping: excluded from the log feed.
        assert_eq!(d.recent.len(), 1, "only the ring-alert reaches the log");
        // ...but all four still count toward the per-mode total.
        assert_eq!(*d.totals.get("iridium").unwrap(), 4);
    }

    fn acars(tail: &str, flight: &str) -> Message {
        Message {
            mode: Mode::AcarsPoa,
            timestamp: chrono::Utc::now(),
            frequency_hz: 131_550_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Acars(xng_types::AcarsCore {
                tail: Some(tail.into()),
                flight: Some(flight.into()),
                label: "H1".into(),
                text: "hi".into(),
                ..Default::default()
            }),
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn acars_creates_flight_entity() {
        let mut d = Dash::default();
        update(&mut d, &acars("N12345", "UA123"));
        update(&mut d, &acars("N12345", "UA123")); // same tail coalesces, counts msgs
        assert_eq!(d.aircraft.len(), 1, "ACARS surfaces an aircraft entity");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let ac = &snap["aircraft"][0];
        assert_eq!(ac["id"], "N12345"); // keyed by tail (no ICAO from ACARS)
        assert_eq!(ac["reg"], "N12345");
        assert_eq!(ac["flight"], "UA123");
        assert_eq!(ac["msgs"], 2);
    }

    #[test]
    fn crc_failed_message_creates_no_aircraft() {
        let mut d = Dash::default();
        let mut m = acars("N99999", "XX999");
        m.decode.crc_ok = false;
        update(&mut d, &m);
        // The bug fix: a corrupt frame must not plant a junk entity...
        assert_eq!(d.aircraft.len(), 0);
        // ...but it still counts toward the per-mode total.
        assert_eq!(*d.totals.get("acars").unwrap(), 1);
    }

    #[test]
    fn aircraft_merges_across_carrier_sources() {
        let mut d = Dash::default();
        // Same tail heard via VHF ACARS and over VDL2 → one entity, two sources.
        update(&mut d, &acars("N12345", "UA100"));
        let mut via_vdl2 = acars("N12345", "UA100");
        via_vdl2.mode = Mode::Vdl2;
        update(&mut d, &via_vdl2);
        assert_eq!(d.aircraft.len(), 1, "carriers coalesce by tail");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let ac = &snap["aircraft"][0];
        assert_eq!(ac["reg"], "N12345");
        assert_eq!(ac["msgs"], 2, "total across sources");
        let srcs = ac["sources"].as_object().unwrap();
        assert!(srcs.contains_key("acars") && srcs.contains_key("vdl2"), "two source rows");
        assert_eq!(srcs["acars"]["msgs"], 1);
        assert_eq!(srcs["vdl2"]["msgs"], 1);
    }

    fn msg(mode: Mode, body: MessageBody) -> Message {
        Message {
            mode,
            timestamp: chrono::Utc::now(),
            frequency_hz: 978_000_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body,
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn pos_seen_is_the_time_of_the_last_position_not_the_last_message() {
        let mut d = Dash::default();
        update(&mut d, &mode_s("40621D", Some((52.26, 3.93))));
        assert!(d.aircraft["40621D"]["pos_seen"].as_u64().is_some());
        d.aircraft.get_mut("40621D").unwrap()["pos_seen"] = json!(1);
        update(&mut d, &mode_s("40621D", None));
        assert_eq!(d.aircraft["40621D"]["pos_seen"], 1);
        update(&mut d, &mode_s("40621D", Some((52.26, 3.93))));
        assert!(d.aircraft["40621D"]["pos_seen"].as_u64().unwrap() > 1);
    }

    fn mode_s(icao: &str, pos: Option<(f64, f64)>) -> Message {
        msg(
            Mode::Adsb,
            MessageBody::ModeS {
                df: 17,
                icao: Some(icao.into()),
                callsign: None,
                altitude_ft: Some(38000),
                squawk: None,
                lat: pos.map(|p| p.0),
                lon: pos.map(|p| p.1),
                speed_kt: None,
                speed_type: None,
                track_deg: None,
                vertical_rate_fpm: None,
                comm_b: None,
                adsb_status: None,
            },
        )
    }

    #[test]
    fn an_unpolled_remote_store_still_expires() {
        let mut d = Dash { remote: Some(Box::default()), ..Dash::default() };
        update(&mut d, &mode_s("AAAAAA", None));
        d.aircraft.get_mut("AAAAAA").unwrap()["seen"] = json!(0);
        update_remote(&mut d, &mode_s("111111", None));
        d.remote.as_mut().unwrap().aircraft.get_mut("111111").unwrap()["seen"] = json!(0);
        update_remote(&mut d, &mode_s("222222", None));
        // Swept under a minute ago: not again yet.
        assert_eq!(d.remote.as_ref().unwrap().aircraft.len(), 2);
        d.remote.as_mut().unwrap().swept = now_s() - 60;
        update_remote(&mut d, &mode_s("222222", None));
        let left: Vec<&String> = d.remote.as_ref().unwrap().aircraft.keys().collect();
        assert_eq!(left, ["222222"]);
        assert!(d.aircraft.contains_key("AAAAAA"), "the local store is left to the poll");
    }

    // After a quiet spell, the first report of an expired aircraft must not
    // renew its row (and the old position and trail) before the sweep looks.
    #[test]
    fn a_report_after_a_quiet_spell_does_not_renew_an_expired_track() {
        let mut d = Dash { remote: Some(Box::default()), ..Dash::default() };
        update_remote(&mut d, &mode_s("111111", Some((10.0, 20.0))));
        let remote = d.remote.as_mut().unwrap();
        assert_eq!(remote.aircraft["111111"]["lat"], 10.0);
        remote.aircraft.get_mut("111111").unwrap()["seen"] = json!(now_s() - EXPIRE_S - 1);
        remote.swept = now_s() - 60;
        update_remote(&mut d, &mode_s("111111", None));
        let row = &d.remote.as_ref().unwrap().aircraft["111111"];
        assert!(row.get("lat").is_none(), "the old position came back: {row}");
    }

    #[test]
    fn remote_aircraft_sharing_a_callsign_stay_separate() {
        let mut d = Dash { remote: Some(Box::default()), ..Dash::default() };
        for icao in ["111111", "222222"] {
            let mut m = mode_s(icao, None);
            if let MessageBody::ModeS { callsign, .. } = &mut m.body {
                *callsign = Some("TEST123".into());
            }
            update_remote(&mut d, &m);
        }
        let remote = &d.remote.as_ref().unwrap().aircraft;
        assert_eq!(remote.len(), 2, "{remote:?}");
        for icao in ["111111", "222222"] {
            assert_eq!(remote[icao]["flight"], "TEST123");
        }
    }

    /// The dashboard's `withRemote`, run under node on three aircraft: the
    /// remote message is newer and carries a newer position, newer without one,
    /// and older than the local one. `None` only when node is not installed;
    /// anything else that goes wrong fails the test.
    fn merged_ages() -> Option<Vec<Value>> {
        use std::io::Write;
        let start = PAGE.find("function withRemote(").expect("the page defines withRemote");
        let end = start + PAGE[start..].find("\n}").expect("withRemote ends at a closing brace in column 0") + 2;
        let script = format!(
            "{}\nconst row = (icao, seen, pos_seen, lat) => ({{ icao, seen, pos_seen, lat, lon: lat }});\n\
             const local = [row('A', 100, 100, 1), row('B', 100, 100, 1), row('C', 300, 300, 1)];\n\
             const remote = [row('A', 340, 340, 2), row('B', 340, 50, 2), row('C', 100, 100, 2)];\n\
             console.log(JSON.stringify(withRemote(local, remote)));",
            &PAGE[start..end]
        );
        let mut node = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        node.stdin.take().expect("piped stdin").write_all(script.as_bytes()).expect("write the script to node");
        let out = node.wait_with_output().expect("wait for node");
        assert!(out.status.success(), "withRemote did not run");
        Some(serde_json::from_slice(&out.stdout).expect("withRemote printed JSON"))
    }

    #[test]
    fn a_merged_aircraft_is_as_new_as_its_newest_message() {
        let Some(rows) = merged_ages() else {
            eprintln!("skipped: node is not installed");
            return;
        };
        let at = |i: usize| (rows[i]["seen"].as_u64(), rows[i]["pos_seen"].as_u64(), rows[i]["lat"].as_u64());
        // A newer remote position: its age, position and time.
        assert_eq!(at(0), (Some(340), Some(340), Some(2)));
        // A newer remote message without a position: the age moves, the position does not.
        assert_eq!(at(1), (Some(340), Some(100), Some(1)));
        // An older remote message changes nothing.
        assert_eq!(at(2), (Some(300), Some(300), Some(1)));
    }

    #[test]
    fn remote_emergencies_are_not_kept() {
        let mut d = Dash { remote: Some(Box::default()), ..Dash::default() };
        let mut m = mode_s("111111", None);
        if let MessageBody::ModeS { squawk, .. } = &mut m.body {
            *squawk = Some("7700".into());
        }
        update_remote(&mut d, &m);
        let remote = d.remote.as_ref().unwrap();
        assert!(remote.alerts.is_empty(), "{:?}", remote.alerts);
        assert!(d.alerts.is_empty(), "{:?}", d.alerts);
        // The same message from this station's own receiver does alert.
        update(&mut d, &m);
        assert_eq!(d.alerts.len(), 1);
    }

    #[test]
    fn remote_aircraft_reach_only_the_remote_list() {
        assert!(snapshot_value(&mut Dash::default(), true)["remote_aircraft"].is_null());
        let mut d = Dash { remote: Some(Box::default()), ..Dash::default() };
        let m = msg(
            Mode::Adsb,
            MessageBody::ModeS {
                df: 17,
                icao: Some("40621D".into()),
                callsign: None,
                altitude_ft: Some(38000),
                squawk: Some("7700".into()),
                lat: Some(52.26),
                lon: Some(3.93),
                speed_kt: None,
                speed_type: None,
                track_deg: None,
                vertical_rate_fpm: None,
                comm_b: None,
                adsb_status: None,
            },
        );
        update_remote(&mut d, &m);
        let snap = snapshot_value(&mut d, true);
        assert_eq!(snap["remote_aircraft"][0]["icao"], "40621D");
        for k in ["aircraft", "messages", "alerts"] {
            assert_eq!(snap[k], json!([]), "{k}");
        }
        assert_eq!(snap["totals"], json!({}));
        for out in [aircraft_json(&d, None), export_geojson(&d), export_gpx(&d), export_kml(&d)] {
            assert!(!out.to_uppercase().contains("40621D"), "{out}");
        }
    }

    #[test]
    fn uat_surfaces_as_aircraft_and_merges_with_adsb_by_icao() {
        let mut d = Dash::default();
        // ADS-B (1090) by ICAO, then UAT (978) for the same aircraft (lowercase
        // address) → one merged aircraft with two sources, plotted on the map.
        update(&mut d, &msg(Mode::Adsb, MessageBody::ModeS {
            df: 17, icao: Some("AC82EC".into()), callsign: None, altitude_ft: Some(35000),
            squawk: None, lat: Some(40.0), lon: Some(-120.0), speed_kt: None, speed_type: None,
            track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: None,
        }));
        update(&mut d, &msg(Mode::Uat, MessageBody::Uat {
            kind: "adsb".into(),
            details: json!({"address": "ac82ec", "callsign": "N5130E", "lat": 40.01, "lon": -120.01, "geometric_altitude": 34000, "ground_speed": 120}),
        }));
        assert_eq!(d.aircraft.len(), 1, "UAT coalesces with ADS-B by ICAO");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let ac = &snap["aircraft"][0];
        assert_eq!(ac["icao"], "AC82EC");
        assert!(ac["lat"].is_number(), "has a map position");
        let srcs = ac["sources"].as_object().unwrap();
        assert!(srcs.contains_key("adsb") && srcs.contains_key("uat"), "two sources");
    }

    #[test]
    fn aircraft_json_emits_readsb_schema() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Adsb, MessageBody::ModeS {
            df: 17, icao: Some("AC82EC".into()), callsign: Some("N5130E".into()),
            altitude_ft: Some(35000), squawk: Some("1200".into()),
            lat: Some(40.0), lon: Some(-120.0), speed_kt: Some(420.0), speed_type: Some("GS".into()),
            track_deg: Some(270.0), vertical_rate_fpm: None, comm_b: None, adsb_status: None,
        }));
        let v: Value = serde_json::from_str(&aircraft_json(&d, None)).unwrap();
        assert!(v["now"].is_number() && v["messages"].is_number());
        let a = &v["aircraft"][0];
        assert_eq!(a["hex"], "ac82ec", "hex is lowercased ICAO");
        assert_eq!(a["flight"], "N5130E");
        assert_eq!(a["alt_baro"], 35000);
        assert_eq!(a["gs"], 420.0);
        assert_eq!(a["squawk"], "1200");
        assert_eq!(a["type"], "adsb_icao", "native DF17 ES");
        assert!(a["lat"].is_number() && a["lon"].is_number() && a["seen_pos"].is_number());
        // receiver.json carries version + (no position configured here).
        let r: Value = serde_json::from_str(&receiver_json(&d)).unwrap();
        assert!(r["version"].as_str().unwrap().starts_with("xng-"));
    }

    #[test]
    fn query_u64_reads_named_keys() {
        assert_eq!(query_u64("/api/messages?after=12&limit=5", "after"), Some(12));
        assert_eq!(query_u64("/api/messages?after=12&limit=5", "limit"), Some(5));
        assert_eq!(query_u64("/api/messages?xafter=3", "after"), None);
        assert_eq!(query_u64("/api/state?messages=0", "messages"), Some(0));
        assert_eq!(query_u64("/api/state", "messages"), None);
    }

    #[test]
    fn messages_after_follows_a_cursor() {
        let mut d = Dash::default();
        for _ in 0..5 {
            d.next_id += 1;
            d.recent.push_back(json!({ "id": d.next_id, "text": format!("m{}", d.next_id) }));
        }
        let v: Value = serde_json::from_str(&messages_after(&d, Some(3), None)).unwrap();
        let ids: Vec<u64> = v["messages"].as_array().unwrap().iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(ids, vec![4, 5]);
        assert_eq!(v["last_id"].as_u64(), Some(5));
        // Without a cursor: the newest `limit`, oldest first.
        let v: Value = serde_json::from_str(&messages_after(&d, None, Some(2))).unwrap();
        let ids: Vec<u64> = v["messages"].as_array().unwrap().iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(ids, vec![4, 5]);
        // A page holds at most `limit`, starting just after the cursor.
        let v: Value = serde_json::from_str(&messages_after(&d, Some(0), Some(2))).unwrap();
        let ids: Vec<u64> = v["messages"].as_array().unwrap().iter().map(|m| m["id"].as_u64().unwrap()).collect();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn query_since_parses_unix() {
        assert_eq!(query_since("/data/aircraft.json"), None);
        assert_eq!(query_since("/data/aircraft.json?since=1700000000"), Some(1_700_000_000));
        assert_eq!(query_since("/data/aircraft.json?foo=1&since=42"), Some(42));
        assert_eq!(query_since("/data/aircraft.json?since=abc"), None);
    }

    // ECO-4: `?since=<unix>` returns only aircraft heard at/after that time.
    #[test]
    fn aircraft_json_since_filters_by_seen() {
        let modes = |icao: &str| {
            msg(Mode::Adsb, MessageBody::ModeS {
                df: 17, icao: Some(icao.into()), callsign: None, altitude_ft: Some(1000),
                squawk: None, lat: None, lon: None, speed_kt: None, speed_type: None,
                track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: None,
            })
        };
        let mut d = Dash::default();
        update(&mut d, &modes("AAAAAA"));
        update(&mut d, &modes("BBBBBB"));
        let now = now_s();
        d.aircraft.get_mut("AAAAAA").unwrap()["seen"] = json!(now - 100);
        d.aircraft.get_mut("BBBBBB").unwrap()["seen"] = json!(now);

        // since just inside the gap → only the freshly-seen aircraft.
        let v: Value = serde_json::from_str(&aircraft_json(&d, Some(now - 50))).unwrap();
        let hexes: Vec<&str> =
            v["aircraft"].as_array().unwrap().iter().filter_map(|a| a["hex"].as_str()).collect();
        assert_eq!(hexes, vec!["bbbbbb"], "{hexes:?}");
        // No filter → both.
        let all: Value = serde_json::from_str(&aircraft_json(&d, None)).unwrap();
        assert_eq!(all["aircraft"].as_array().unwrap().len(), 2);
    }

    // ECO-5: GeoJSON export is RFC 7946 with [lon, lat] coordinate order, and
    // a moved aircraft also yields a LineString trail.
    #[test]
    fn export_geojson_is_rfc7946_lon_lat() {
        let mut d = Dash::default();
        let fix = |lat: f64, lon: f64| {
            msg(Mode::Adsb, MessageBody::ModeS {
                df: 17, icao: Some("AC82EC".into()), callsign: Some("N5130E".into()),
                altitude_ft: Some(35000), squawk: None, lat: Some(lat), lon: Some(lon),
                speed_kt: None, speed_type: None, track_deg: None, vertical_rate_fpm: None,
                comm_b: None, adsb_status: None,
            })
        };
        update(&mut d, &fix(40.0, -120.0));
        update(&mut d, &fix(40.5, -120.5)); // moves → trail grows

        let v: Value = serde_json::from_str(&export_geojson(&d)).unwrap();
        assert_eq!(v["type"], "FeatureCollection");
        let feats = v["features"].as_array().unwrap();
        let point = feats.iter().find(|f| f["geometry"]["type"] == "Point").unwrap();
        // GeoJSON is [lon, lat] — longitude first.
        assert_eq!(point["geometry"]["coordinates"][0], -120.5);
        assert_eq!(point["geometry"]["coordinates"][1], 40.5);
        assert_eq!(point["properties"]["kind"], "aircraft");
        assert_eq!(point["properties"]["flight"], "N5130E");
        let line = feats.iter().find(|f| f["geometry"]["type"] == "LineString").unwrap();
        let c = line["geometry"]["coordinates"].as_array().unwrap();
        assert!(c.len() >= 2, "trail has ≥2 points");
        assert_eq!(c[0][0], -120.0, "first trail point lon-first");
    }

    // The map icon needs the station kind: transponder class, aids to
    // navigation (type, virtual), base stations. It sticks across reports.
    #[test]
    fn vessel_keeps_station_kind_for_map_icons() {
        let mut d = Dash::default();
        let ais = |t: u8, mmsi: u32, det: Value| {
            msg(Mode::Ais, MessageBody::Ais { nmea: vec![], msg_type: Some(t), mmsi: Some(mmsi), details: Some(det) })
        };
        update(&mut d, &ais(18, 338_000_001, json!({ "lat": 1.0, "lon": 2.0 })));
        update(&mut d, &ais(24, 338_000_001, json!({ "ship_type": 37, "to_bow": 8, "to_stern": 4 })));
        update(&mut d, &ais(21, 992_576_001, json!({ "aton_type": 30, "virtual_aid": true, "lat": 1.0, "lon": 2.0 })));
        update(&mut d, &ais(4, 2_573_000, json!({ "lat": 1.0, "lon": 2.0 })));
        assert_eq!(d.vessels[&338_000_001]["class"], "B");
        assert_eq!(d.vessels[&338_000_001]["shiptype"], 37);
        assert_eq!(d.vessels[&338_000_001]["length"], 12);
        assert_eq!(d.vessels[&992_576_001]["aid_type"], 30);
        assert_eq!(d.vessels[&992_576_001]["virtual_aid"], true);
        assert_eq!(d.vessels[&2_573_000]["base_station"], true);
    }

    // ECO-5: GPX uses lat/lon ATTRIBUTES (opposite field order from GeoJSON).
    #[test]
    fn export_gpx_uses_lat_lon_attributes() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Ais, MessageBody::Ais {
            nmea: vec![], msg_type: Some(1), mmsi: Some(123456789),
            details: Some(json!({ "mmsi": 123456789, "lat": 37.5, "lon": -122.3 })),
        }));
        let gpx = export_gpx(&d);
        assert!(gpx.starts_with("<?xml"), "{gpx}");
        assert!(gpx.contains("<gpx version=\"1.1\""), "{gpx}");
        assert!(gpx.contains("lat=\"37.5\" lon=\"-122.3\""), "{gpx}");
        assert!(gpx.trim_end().ends_with("</gpx>"));
    }

    // ECO-5: KML <coordinates> are lon,lat (lon first, like GeoJSON).
    #[test]
    fn export_kml_coordinates_are_lon_lat() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Ais, MessageBody::Ais {
            nmea: vec![], msg_type: Some(1), mmsi: Some(123456789),
            details: Some(json!({ "mmsi": 123456789, "lat": 37.5, "lon": -122.3 })),
        }));
        let kml = export_kml(&d);
        assert!(kml.contains("<kml xmlns=\"http://www.opengis.net/kml/2.2\">"), "{kml}");
        assert!(kml.contains("<coordinates>-122.3,37.5</coordinates>"), "{kml}");
        assert!(kml.trim_end().ends_with("</kml>"));
    }

    // ADSB-8a: the readsb `type` provenance field. DF18 maps via the
    // CF-derived source class; bare Mode S is mode_s but must not downgrade a
    // more specific class already recorded for the aircraft.
    // XM-6: ADS-B / AIS / DSC / SARSAT / STD-C distress events all land on one
    // aggregated alerting surface; routine traffic does not.
    #[test]
    fn xm6_aggregates_cross_mode_distress() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Adsb, MessageBody::ModeS {
            df: 17, icao: Some("ABC123".into()), callsign: None, altitude_ft: None,
            squawk: Some("7700".into()), lat: Some(1.0), lon: Some(2.0), speed_kt: None,
            speed_type: None, track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: None,
        }));
        update(&mut d, &msg(Mode::Ais, MessageBody::Ais {
            nmea: vec![], msg_type: Some(1), mmsi: Some(970_123_456),
            details: Some(json!({"distress": "AIS-SART", "lat": 3.0, "lon": 4.0})),
        }));
        update(&mut d, &msg(Mode::Dsc, MessageBody::Dsc {
            kind: "distress_alert".into(), details: json!({"from": "123456789", "nature": "sinking"}),
        }));
        update(&mut d, &msg(Mode::Sarsat, MessageBody::Sarsat {
            kind: "ELT - Serial".into(),
            details: json!({"hex_id": "ABCDEF0123456789ABCDE", "protocol_type": "ELT - Serial",
                            "position": {"latitude": 5.0, "longitude": 6.0}}),
        }));
        update(&mut d, &msg(Mode::StdC, MessageBody::StdC {
            name: "MaritimeDistressAlerting".into(), text: None, details: json!({"priority": "distress"}),
        }));
        // Routine traffic must NOT raise alerts.
        update(&mut d, &msg(Mode::Adsb, MessageBody::ModeS {
            df: 17, icao: Some("DEF456".into()), callsign: None, altitude_ft: None,
            squawk: Some("1200".into()), lat: None, lon: None, speed_kt: None,
            speed_type: None, track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: None,
        }));
        update(&mut d, &msg(Mode::Dsc, MessageBody::Dsc {
            kind: "individual_station_call".into(), details: json!({"from": "111111111"}),
        }));

        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let alerts = snap["alerts"].as_array().unwrap();
        assert_eq!(alerts.len(), 5, "five distinct distress events: {alerts:?}");
        let by_mode = |m: &str| alerts.iter().find(|a| a["mode"] == m).unwrap().clone();
        assert_eq!(by_mode("adsb")["kind"], "general-emergency");
        assert_eq!(by_mode("adsb")["id"], "ABC123");
        assert_eq!(by_mode("ais")["kind"], "AIS-SART");
        assert_eq!(by_mode("ais")["lat"], 3.0);
        assert!(by_mode("dsc")["kind"].as_str().unwrap().contains("sinking"));
        assert!(by_mode("sarsat")["kind"].as_str().unwrap().contains("ELT"));
        assert_eq!(by_mode("sarsat")["lat"], 5.0);
        assert!(by_mode("std-c")["kind"].as_str().unwrap().contains("MaritimeDistressAlerting"));
    }

    #[test]
    fn provenance_type_maps_and_resists_mode_s_downgrade() {
        let modes = |df: u8, icao: &str, st: Option<Value>| {
            msg(Mode::Adsb, MessageBody::ModeS {
                df, icao: Some(icao.into()), callsign: None, altitude_ft: Some(10000),
                squawk: None, lat: None, lon: None, speed_kt: None, speed_type: None,
                track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: st,
            })
        };
        let type_of = |d: &Dash, hex: &str| -> String {
            let v: Value = serde_json::from_str(&aircraft_json(d, None)).unwrap();
            v["aircraft"].as_array().unwrap().iter()
                .find(|x| x["hex"] == hex).unwrap()["type"].as_str().unwrap().to_string()
        };
        let mut d = Dash::default();
        // DF18 ADS-R rebroadcast → adsr_icao.
        update(&mut d, &modes(18, "ABCDEF", Some(json!({"source_addr_type": "adsr_icao"}))));
        assert_eq!(type_of(&d, "abcdef"), "adsr_icao");
        // A later bare Mode S (DF20) frame must NOT downgrade it.
        update(&mut d, &modes(20, "ABCDEF", None));
        assert_eq!(type_of(&d, "abcdef"), "adsr_icao", "mode_s must not downgrade adsr");
        // DF18 fine TIS-B with non-ICAO address → tisb_other.
        update(&mut d, &modes(18, "DDEEFF", Some(json!({"source_addr_type": "tisb_non_icao"}))));
        assert_eq!(type_of(&d, "ddeeff"), "tisb_other");
        // An aircraft seen only via DF20 surveillance → mode_s.
        update(&mut d, &modes(20, "123456", None));
        assert_eq!(type_of(&d, "123456"), "mode_s");
        // Native ADS-B (DF17) then an ADS-R rebroadcast of the same ICAO: the
        // rebroadcast must NOT downgrade/flip-flop the native class.
        update(&mut d, &modes(17, "AA11BB", None));
        assert_eq!(type_of(&d, "aa11bb"), "adsb_icao");
        update(&mut d, &modes(18, "AA11BB", Some(json!({"source_addr_type": "adsr_icao"}))));
        assert_eq!(type_of(&d, "aa11bb"), "adsb_icao", "adsr must not downgrade native adsb");
        update(&mut d, &modes(17, "AA11BB", None));
        assert_eq!(type_of(&d, "aa11bb"), "adsb_icao", "no flip-flop on the next native frame");
        // Intra-class stability (total-order ranking): a non-ICAO TIS-B frame
        // must not flip an already-recorded ICAO TIS-B label, even though both
        // are "TIS-B" — distinct ranks make it deterministic regardless of order.
        update(&mut d, &modes(18, "C0FFEE", Some(json!({"source_addr_type": "tisb_icao"}))));
        assert_eq!(type_of(&d, "c0ffee"), "tisb_icao");
        update(&mut d, &modes(18, "C0FFEE", Some(json!({"source_addr_type": "tisb_non_icao"}))));
        assert_eq!(type_of(&d, "c0ffee"), "tisb_icao", "non-ICAO TIS-B must not flip ICAO TIS-B");
    }

    #[test]
    fn hfdl_position_surfaces_as_aircraft_and_merges_by_icao() {
        let mut d = Dash::default();
        // ADS-B (1090) by ICAO, then an HFDL performance-data position report for
        // the same aircraft (ICAO back-filled by the decoder onto the position
        // object) → one merged aircraft, two sources, plotted on the map.
        update(&mut d, &msg(Mode::Adsb, MessageBody::ModeS {
            df: 17, icao: Some("40612F".into()), callsign: None, altitude_ft: Some(38000),
            squawk: None, lat: Some(51.0), lon: Some(0.5), speed_kt: None, speed_type: None,
            track_deg: None, vertical_rate_fpm: None, comm_b: None, adsb_status: None,
        }));
        update(&mut d, &msg(Mode::Hfdl, MessageBody::Hfdl {
            kind: "performance-data".into(),
            details: json!({
                "who": {"dir": "downlink", "gs_id": 1, "aircraft_id": 0x42, "icao": "40612F"},
                "position": {"lat": 51.02, "lon": 0.55, "utc_s": 3600, "flight": "BA117", "icao": "40612F"},
            }),
        }));
        assert_eq!(d.aircraft.len(), 1, "HFDL coalesces with ADS-B by ICAO");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let ac = &snap["aircraft"][0];
        assert_eq!(ac["icao"], "40612F");
        assert_eq!(ac["flight"], "BA117", "flight from the HFDL position report");
        assert!(ac["lat"].is_number(), "HFDL fix gives a map position");
        let srcs = ac["sources"].as_object().unwrap();
        assert!(srcs.contains_key("adsb") && srcs.contains_key("hfdl"), "two sources");
        // An HFDL event with no resolved ICAO (uplink/pre-logon) plots nothing.
        update(&mut d, &msg(Mode::Hfdl, MessageBody::Hfdl {
            kind: "squitter".into(),
            details: json!({"gs_id": 1, "gs_name": "San Francisco, USA"}),
        }));
        assert_eq!(d.aircraft.len(), 1, "ICAO-less HFDL event adds no aircraft");
    }

    /// FANET frames, through the real decoder: a tracker becomes a beacon
    /// once it reports a position, picks up its name whenever that was
    /// heard, and a distress ground state raises an alert.
    #[test]
    fn fanet_devices_become_named_beacons() {
        use xng_mode_lora::fanet::{self, FrameBuilder};
        let fanet_msg = |frame: Vec<u8>| {
            let d = fanet::decode(&frame).unwrap();
            let mut m = msg(Mode::Fanet, MessageBody::Fanet { kind: d.kind, details: d.details });
            m.frequency_hz = 868_200_000;
            m.signal.snr_db = Some(7.25);
            m
        };
        let mut d = Dash::default();
        // The name arrives first: nothing to plot yet.
        update(&mut d, &fanet_msg(FrameBuilder::new(2, 0x07, 0x2A10).payload(b"Survey UAV 2").build()));
        assert!(d.beacons.is_empty(), "a name alone plots nothing");
        let p = fanet::tracking_payload(46.66, 7.78, 820, 7, false, 54.0, 1.5, 90.0);
        update(&mut d, &fanet_msg(FrameBuilder::new(1, 0x07, 0x2A10).payload(&p).build()));
        let b = &d.beacons["fanet:072A10"];
        assert_eq!(b["name"], "Survey UAV 2");
        assert_eq!(b["subtype"], "uav");
        assert_eq!(b["manufacturer"], "SoftRF");
        assert_eq!(b["alt"], 820.0);
        assert_eq!(b["speed_ms"], 15.0);
        assert_eq!(b["climb_ms"], 1.5);
        assert_eq!(b["course"], 90.0);
        assert_eq!(b["freq_hz"], 868_200_000u64);
        assert_eq!(b["snr"], 7.3);
        assert_eq!(b["msgs"], 1);

        // The decoder also reports a UAV tracker in the common drone
        // schema: it joins the drones without disturbing the beacon.
        let mut dm = msg(Mode::Fanet, MessageBody::Drone {
            protocol: "fanet".into(),
            kind: "tracking".into(),
            details: json!({ "id": "072A10", "transport": "lora", "ua_type": "uav", "description": "Survey UAV 2",
                "status": "airborne", "lat": 46.66, "lon": 7.78, "alt_msl_m": 820.0, "speed_mps": 15.0 }),
        });
        dm.frequency_hz = 868_200_000;
        update(&mut d, &dm);
        let u = &d.drones["fanet:072A10"];
        assert_eq!(u["description"], "Survey UAV 2");
        assert_eq!(u["mode"], "fanet");
        assert_eq!(u["trail"].as_array().unwrap().len(), 1);
        assert_eq!(d.beacons["fanet:072A10"]["msgs"], 1);

        // A text message attaches to the device it came from.
        update(&mut d, &fanet_msg(FrameBuilder::new(3, 0x07, 0x2A10).payload(b"\0returning").build()));
        assert_eq!(d.beacons["fanet:072A10"]["text"], "returning");
        assert_eq!(d.beacons["fanet:072A10"]["msgs"], 2);

        // A weather station keeps its measurements together.
        let mut wx = vec![0x80 | 0x40 | 0x20];
        wx.extend(fanet::encode_absolute_position(46.6449, 7.6514));
        wx.extend([25, 171, 90, 0x80 | 31]);
        update(&mut d, &fanet_msg(FrameBuilder::new(4, 0x01, 0x010B).payload(&wx).build()));
        let w = &d.beacons["fanet:01010B"];
        assert_eq!(w["subtype"], "ground_station");
        assert_eq!(w["gateway"], true);
        assert_eq!(w["weather"]["temperature_c"], 12.5);
        assert_eq!(w["weather"]["wind_gust_kmh"], 31.0);

        // Ground tracking that calls for medical help is an alert.
        let mut g = fanet::encode_absolute_position(46.68, 7.84).to_vec();
        g.push(0xD0);
        update(&mut d, &fanet_msg(FrameBuilder::new(7, 0x20, 0x0101).payload(&g).build()));
        assert_eq!(d.beacons["fanet:200101"]["ground"], "need_medical_help");
        assert_eq!(d.alerts["fanet:200101"]["kind"], "fanet: need medical help");

        // A truncated tracking frame places nothing.
        update(&mut d, &fanet_msg(vec![0x01, 0x11, 0x55, 0x55, 1, 2, 3]));
        assert!(!d.beacons.contains_key("fanet:115555"));
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        assert_eq!(snap["beacons"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn decoded_rs41_frame_reaches_the_map_and_console() {
        // The rs1729/RS rs41.txt example frame (sonde K1930293, near Zagreb),
        // through the real decoder: its fix is nested under gps_pos.
        const RS41_FRAME: &str = "8635f44093df1a602c87e0fa0521e8943d9cef4c7a67393f6d39fb546461f2111b6447ab79a746c80350cda5344157f8c0c12234f46902220f792816174b313933303239331a00000300000a00002f0007322ce53e31991abf12dada3eb68468c16755d51c7a2a15310216060245f302000d08a31607821e08bb210219060243f302000000000000000000000000000000220d7c1e0807d03cdc071fd81ddb19d70a8d0eb602b60cb518d40692ff00ff00ff001c277d59b8d83301ff0f881f0f38f4fe18b283038735ff000000003eb8ff4947201e6e3aff55415f13fc6e005440440cf100009e9f7406f85800832b631719d70010bebc172a8b00000000000000000000000000000000000000000000a48b7b15366181193ef05d07e1245b1be0f721f801f60804107b0b76110000000000000000000000000000000000ecc7";
        let bytes: Vec<u8> = (0..RS41_FRAME.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&RS41_FRAME[i..i + 2], 16).unwrap())
            .collect();
        let decoded = xng_mode_sonde::decode_dewhitened(&bytes).unwrap();
        let m = xng_mode_sonde::to_message(&decoded, 403_000_000, -30.0, msg(Mode::Sonde, MessageBody::Sonde {
            kind: String::new(),
            details: Value::Null,
        }).source);
        let mut d = Dash::default();
        update(&mut d, &m);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let b = &snap["beacons"][0];
        assert_eq!(b["id"], "K1930293");
        assert_eq!(b["kind"], "rs41");
        assert_eq!(b["freq_hz"], 403_000_000);
        let (lat, lon) = (b["lat"].as_f64().unwrap(), b["lon"].as_f64().unwrap());
        assert!((45.0..47.0).contains(&lat) && (15.0..17.0).contains(&lon), "near Zagreb: {lat},{lon}");
        assert!(b["alt"].as_f64().unwrap() > 0.0);
        let line = crate::outputs::console::summary(&m);
        assert!(line.contains("id=\"K1930293\""), "{line}");
        assert!(line.contains(&format!("pos={lat:.4},{lon:.4}")), "{line}");
    }

    /// The ADS-L corpus packets, decoded by the real decoder, as messages.
    fn adsl_messages(name: &str) -> Vec<Message> {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/xng-mode-adsl/tests/data/corpus.json"
        ))
        .unwrap();
        let corpus: Value = serde_json::from_str(&text).unwrap();
        let case = corpus["packets"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap();
        let hex = case["packet"].as_str().unwrap();
        let bytes: Vec<u8> =
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let frame = xng_mode_adsl::Frame::parse(&bytes).unwrap();
        let f = xng_mode_adsl::AdslFrame {
            wire_bytes: bytes,
            frame,
            phy: xng_mode_adsl::Phy::MBand,
            rssi_dbfs: -21.0,
            snr_db: 14.0,
            freq_offset_hz: 0.0,
            corrected_bits: 0,
            crc8_ok: None,
        };
        let source = msg(Mode::AdsL, MessageBody::AdsL { kind: String::new(), details: Value::Null }).source;
        xng_mode_adsl::to_messages(&f, 868_200_000, source)
    }

    #[test]
    fn adsl_traffic_becomes_a_map_entity_with_its_details() {
        let mut d = Dash::default();
        // A Status packet from an aircraft not seen yet plots nothing.
        for m in adsl_messages("status_v1") {
            update(&mut d, &m);
        }
        assert!(d.beacons.is_empty(), "status alone has no position");
        for m in adsl_messages("traffic_glider_icao_v0") {
            let line = crate::outputs::console::summary(&m);
            assert!(line.contains("ADS-L traffic icao:3C5EE2 glider pos=47.5000,8.5000"), "{line}");
            assert!(line.contains("alt=1000m gs=120.0m/s trk=90 vs=+10.0m/s [m]"), "{line}");
            update(&mut d, &m);
        }
        for m in adsl_messages("status_v1") {
            update(&mut d, &m);
        }
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let b = &snap["beacons"][0];
        assert_eq!(b["mode"], "ads-l");
        assert_eq!(b["id"], "3C5EE2");
        assert_eq!(b["addr_type"], "icao");
        assert_eq!(b["category"], "glider");
        assert_eq!(b["lat"], 47.5);
        assert_eq!(b["alt"], 1000);
        assert_eq!(b["speed_ms"], 120.0);
        assert_eq!(b["course"], 90.0);
        assert_eq!(b["climb_ms"], 10.0);
        assert_eq!(b["freq_hz"], 868_200_000);
        assert_eq!(b["band"], "m");
        assert_eq!(b["snr"], 14.0);
        assert_eq!(b["msgs"], 2, "traffic + the status that followed");
        assert_eq!(b["status"]["m_band_receive"], "full");
        assert_eq!(b["status"]["receives"][0], "flarm");
    }

    #[test]
    fn adsl_uplink_plots_each_relayed_aircraft() {
        let mut d = Dash::default();
        let msgs = adsl_messages("traffic_uplink_three_targets_v1");
        assert_eq!(msgs.len(), 3);
        for m in &msgs {
            update(&mut d, m);
        }
        assert_eq!(d.beacons.len(), 3, "one entity per relayed target, none for the station");
        let drone = &d.beacons["ads-l:2A0F31"];
        assert_eq!(drone["category"], "uas_open");
        assert_eq!(drone["via"], "0A0B0C");
        // A no-fix report for a known aircraft keeps its last position and
        // drops the fields the new report no longer carries.
        let mut m = msgs[1].clone();
        if let MessageBody::AdsL { details, .. } = &mut m.body {
            let o = details.as_object_mut().unwrap();
            for k in ["lat", "lon", "ground_speed_mps", "track_deg", "uplink_station"] {
                o.remove(k);
            }
        }
        update(&mut d, &m);
        let drone = &d.beacons["ads-l:2A0F31"];
        assert!(drone.get("lat").is_some());
        assert!(drone.get("speed_ms").is_none() && drone.get("via").is_none());
    }

    #[test]
    fn sonde_creates_a_map_beacon() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Sonde, MessageBody::Sonde {
            kind: "rs41".into(),
            // The shape the RS41 decoder really emits: the fix under gps_pos.
            details: json!({"serial": "R1234567", "frame_num": 4321, "battery_v": 2.9,
                "gps_pos": {"lat": -34.72, "lon": 138.69, "alt_m": 12000.0, "speed_ms": 8.0,
                    "course_deg": 90.0, "climb_ms": 5.1, "num_sv": 9}}),
        }));
        assert_eq!(d.beacons.len(), 1, "radiosonde becomes a beacon entity");
        // No GPS fix yet (CRC failed / no satellites): nothing on the map.
        update(&mut d, &msg(Mode::Sonde, MessageBody::Sonde {
            kind: "rs41".into(),
            details: json!({"serial": "S7654321", "gps_pos": null}),
        }));
        update(&mut d, &msg(Mode::Sonde, MessageBody::Sonde {
            kind: "rs41".into(),
            details: json!({"serial": "S7654321", "gps_pos": {"lat": 180.0, "lon": 0.0, "num_sv": 0}}),
        }));
        assert_eq!(d.beacons.len(), 1, "a sonde without a fix plots nothing");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let b = &snap["beacons"][0];
        assert_eq!(b["mode"], "sonde");
        assert_eq!(b["id"], "R1234567");
        assert_eq!(b["lat"], -34.72);
        assert_eq!(b["lon"], 138.69);
        assert_eq!(b["alt"], 12000.0);
        assert_eq!(b["climb_ms"], 5.1);
        assert_eq!(b["sats"], 9);
        assert_eq!(b["frame"], 4321);
        // A beacon with no position (e.g. a DSC routine call) creates nothing.
        update(&mut d, &msg(Mode::Dsc, MessageBody::Dsc { kind: "individual".into(), details: json!({"from": 1234}) }));
        assert_eq!(d.beacons.len(), 1, "no-position message plots no beacon");
    }

    #[test]
    fn navaid_observations_update_one_channel() {
        let mut d = Dash::default();
        let body = |radial: f64, ident: Option<&str>| MessageBody::Navaid {
            kind: "vor".into(),
            ident: ident.map(str::to_string),
            details: json!({"status": "normal", "cn0_dbhz": 47.2, "vor": {"radial_deg": radial, "radial_std_deg": 0.6}, "ils": []}),
        };
        update(&mut d, &msg(Mode::Vor, body(123.0, Some("SAC"))));
        update(&mut d, &msg(Mode::Vor, body(124.0, None)));
        assert_eq!(d.navaids.len(), 1);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let n = &snap["navaids"][0];
        assert_eq!(n["ident"], "SAC", "the last ident is kept");
        assert_eq!(n["radial"], 124.0, "the latest radial wins");
        assert_eq!(n["msgs"], 2);
        // An interval with no carrier (sent with crc_ok false) still updates
        // the channel and clears the readings.
        let mut m = msg(Mode::Vor, MessageBody::Navaid {
            kind: "vor".into(),
            ident: None,
            details: json!({"status": "no_signal", "level_dbfs": -60.0}),
        });
        m.decode.crc_ok = false;
        update(&mut d, &m);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let n = &snap["navaids"][0];
        assert_eq!(n["status"], "no_signal");
        assert!(n.get("radial").is_none() && n.get("cn0").is_none());
        assert_eq!(n["msgs"], 3);
    }

    #[test]
    fn time_frames_update_one_station_entity() {
        let mut d = Dash::default();
        let body = |utc: &str, valid: bool| MessageBody::Time {
            station: "DCF77".into(),
            details: json!({"kind": "time", "utc": utc, "valid": valid, "snr_db": 35.2,
                "sync_strength": 21.6, "clock_offset_ms": -1.06, "propagation_ms": 1.4,
                "propagation_model": "ground-wave", "clock_reference": "live"}),
        };
        update(&mut d, &msg(Mode::Time, body("2026-12-02T08:45:00+00:00", true)));
        // An unverified frame refreshes reception but not the time.
        let mut m = msg(Mode::Time, body("2026-12-02T09:99:00+00:00", false));
        m.decode.crc_ok = false;
        update(&mut d, &m);
        assert_eq!(d.time_stations.len(), 1);
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let t = &snap["time_stations"][0];
        assert_eq!(t["station"], "DCF77");
        assert_eq!(t["utc"], "2026-12-02T08:45:00+00:00");
        assert_eq!(t["clock_offset_ms"], -1.06);
        assert_eq!(t["frames"], 1);
    }

    fn drone(mode: Mode, protocol: &str, kind: &str, details: Value) -> Message {
        msg(mode, MessageBody::Drone { protocol: protocol.into(), kind: kind.into(), details })
    }

    #[test]
    fn drone_messages_merge_into_one_entity() {
        let mut d = Dash::default();
        // Bluetooth 4 style: position first, known only by transmitter address.
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "location", json!({
            "id": "aa:bb:cc:dd:ee:ff", "sender": "aa:bb:cc:dd:ee:ff", "transport": "bt_legacy",
            "lat": 45.5, "lon": -122.9, "alt_geo_m": 120.0,
            "odid": { "location": { "status": "airborne" } },
        })));
        assert_eq!(d.drones.len(), 1);
        // Then its Basic ID arrives: same transmitter, now with a serial.
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "basic_id", json!({
            "id": "1581F5FKD229N00C0123", "sender": "aa:bb:cc:dd:ee:ff", "serial": "1581F5FKD229N00C0123",
            "operator": { "id": "USA-OP-1" },
            "odid": { "basic_id": [{ "id_type": "serial_number" }] },
        })));
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "system", json!({
            "id": "1581F5FKD229N00C0123", "sender": "aa:bb:cc:dd:ee:ff",
            "operator": { "lat": 45.49, "lon": -122.91 },
        })));
        assert_eq!(d.drones.len(), 1, "the address-keyed entity folds into the ID-keyed one");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let e = &snap["drones"][0];
        assert_eq!(e["id"], "1581F5FKD229N00C0123");
        assert_eq!((e["protocol"].as_str(), e["mode"].as_str(), e["kind"].as_str()), (Some("open_drone_id"), Some("extern"), Some("system")));
        // The position of the first message survives the later, position-less ones.
        assert_eq!((e["lat"].as_f64(), e["lon"].as_f64(), e["alt_geo_m"].as_f64()), (Some(45.5), Some(-122.9), Some(120.0)));
        assert_eq!(e["msgs"], 3);
        assert_eq!(e["trail"].as_array().map(Vec::len), Some(1));
        // Objects merge one level deep; scalars replace.
        assert_eq!(e["operator"], json!({ "id": "USA-OP-1", "lat": 45.49, "lon": -122.91 }));
        assert!(e["odid"]["location"].is_object() && e["odid"]["basic_id"].is_array());
        assert!(e["first_seen"].as_u64().is_some() && e["pos_seen"].as_u64().is_some());
        // Positioned drones are exported.
        let geo: Value = serde_json::from_str(&export_geojson(&d)).unwrap();
        assert!(geo["features"].as_array().unwrap().iter().any(|f| f["properties"]["id"] == "1581F5FKD229N00C0123"));
    }

    #[test]
    fn drone_entity_follows_its_transmitter_across_id_changes() {
        let mut d = Dash::default();
        let from = |id: &str, extra: Value| {
            let mut det = json!({ "id": id, "sender": "aa:bb:cc:dd:ee:01" });
            det.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            drone(Mode::Extern, "open_drone_id", "pack", det)
        };
        // Known first by a UTM UUID, with a position; then by its serial.
        update(&mut d, &from("0102-uuid", json!({ "lat": 45.5, "lon": -122.9 })));
        update(&mut d, &from("SERIAL1", json!({ "serial": "SERIAL1" })));
        assert_eq!(d.drones.len(), 1);
        let e = &d.drones["open_drone_id:SERIAL1"];
        assert_eq!((e["lat"].as_f64(), e["msgs"].as_u64(), e["id"].as_str()), (Some(45.5), Some(2), Some("SERIAL1")));

        // An entity for the ID already exists (heard without an address)
        // when an address-keyed one with the position turns out to be it.
        let mut d = Dash::default();
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "pack", json!({ "id": "SERIAL2", "serial": "SERIAL2" })));
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "location", json!({
            "id": "aa:bb:cc:dd:ee:02", "sender": "aa:bb:cc:dd:ee:02", "lat": 10.0, "lon": 20.0,
        })));
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "basic_id", json!({ "id": "SERIAL2", "sender": "aa:bb:cc:dd:ee:02" })));
        assert_eq!(d.drones.len(), 1);
        let e = &d.drones["open_drone_id:SERIAL2"];
        assert_eq!((e["lat"].as_f64(), e["msgs"].as_u64()), (Some(10.0), Some(3)));
        assert_eq!(e["trail"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn drone_emergency_reaches_the_distress_list() {
        let mut d = Dash::default();
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "location", json!({ "id": "A1", "lat": 1.0, "lon": 2.0 })));
        assert!(d.alerts.is_empty());
        update(&mut d, &drone(Mode::Extern, "open_drone_id", "location", json!({
            "id": "A1", "lat": 1.0, "lon": 2.0, "emergency": true, "description": "Lost link",
        })));
        let a = &d.alerts["extern:A1"];
        assert_eq!((a["kind"].as_str(), a["lat"].as_f64()), (Some("drone emergency: Lost link"), Some(1.0)));
    }

    #[test]
    fn positionless_drone_detections_are_listed_and_keyed_by_protocol() {
        let mut d = Dash::default();
        let mut m = drone(Mode::Extern, "elrs", "rf_link", json!({ "id": "2.4GHz", "confidence": 0.8, "rf": { "hops": 80 } }));
        m.signal.snr_db = Some(14.0);
        update(&mut d, &m);
        update(&mut d, &drone(Mode::Extern, "dji-ocusync", "rf_link", json!({ "id": "2.4GHz", "confidence": 0.6 })));
        // No id, and a frame that failed its integrity check: no entity.
        update(&mut d, &drone(Mode::Extern, "elrs", "rf_link", json!({ "confidence": 0.9 })));
        let mut bad = drone(Mode::Extern, "elrs", "rf_link", json!({ "id": "junk" }));
        bad.decode.crc_ok = false;
        update(&mut d, &bad);
        assert_eq!(d.drones.len(), 2);
        let e = &d.drones["elrs:2.4GHz"];
        assert_eq!((e["confidence"].as_f64(), e["snr"].as_f64(), e["rf"]["hops"].as_u64()), (Some(0.8), Some(14.0), Some(80)));
        assert!(e.get("lat").is_none() && e.get("trail").is_none());
        let geo: Value = serde_json::from_str(&export_geojson(&d)).unwrap();
        assert_eq!(geo["features"].as_array().map(Vec::len), Some(0), "nothing to export without a position");
    }

    #[test]
    fn eot_creates_a_train_entity() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Eot, MessageBody::Eot {
            kind: "eot".into(),
            details: json!({"unit_addr": 96147, "pressure_psi": 29, "motion": 1, "marker_light": 0}),
        }));
        update(&mut d, &msg(Mode::Eot, MessageBody::Eot {
            kind: "eot".into(),
            details: json!({"unit_addr": 96147, "pressure_psi": 31, "motion": 1, "marker_light": 0}),
        }));
        assert_eq!(d.trains.len(), 1, "same unit coalesces");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let t = &snap["trains"][0];
        assert_eq!(t["unit"], "96147");
        assert_eq!(t["pressure"], 31, "latest pressure wins");
        assert_eq!(t["msgs"], 2);
    }

    #[test]
    fn flex_and_pocsag_create_pager_entities() {
        let mut d = Dash::default();
        update(&mut d, &msg(Mode::Flex, MessageBody::Flex {
            kind: "alpha".into(),
            details: json!({"capcode": 1234567, "function": 3, "baud": 1600, "text": "PAGE TEXT"}),
        }));
        update(&mut d, &msg(Mode::Pocsag, MessageBody::Pocsag {
            kind: "numeric".into(),
            details: json!({"capcode": 1234567, "function": 0, "baud": 1200, "text": "12345"}),
        }));
        // Same capcode, different protocol → two distinct pager entities.
        assert_eq!(d.pagers.len(), 2, "flex + pocsag keyed separately by proto");
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let protos: Vec<&str> = snap["pagers"].as_array().unwrap().iter()
            .map(|p| p["proto"].as_str().unwrap()).collect();
        assert!(protos.contains(&"flex") && protos.contains(&"pocsag"));
    }
    #[test]
    fn itc_messages_build_the_rail_table() {
        let mut d = Dash::default();
        let itc = |kind: &str, details: Value| {
            msg(Mode::Itc, MessageBody::Itc { kind: kind.into(), details })
        };
        update(&mut d, &itc("beacon", json!({"radio_id": "185872", "latitude": 41.5, "longitude": -93.6, "channel": 114})));
        update(&mut d, &itc("control", json!({"radio_id": "185872", "sequence": 9,
            "grants": [{"radio_id": "1d4419", "amount": 6}]})));
        update(&mut d, &itc("wayside", json!({"wayside": "7731800115901", "railroad": 731,
            "status": "7def00", "summary": "sw1=normal sig1=stop", "layout": "guessed"})));
        update(&mut d, &itc("wayside", json!({"wayside": "7731800115901", "railroad": 731,
            "status": "bdef00", "summary": "sw1=reverse sig1=stop", "layout": "guessed", "changed": true})));
        update(&mut d, &itc("slot_request", json!({"transmitter": "a38073", "receiver": "185872"})));
        let snap: Value = serde_json::from_str(&snapshot(&mut d)).unwrap();
        let find = |role: &str, id: &str| {
            snap["rail"].as_array().unwrap().iter().find(|e| e["role"] == role && e["id"] == id).cloned().unwrap()
        };
        let base = find("base", "185872");
        assert_eq!((base["lat"].as_f64(), base["channel"].as_u64(), base["frames"].as_u64()), (Some(41.5), Some(114), Some(1)));
        let w = find("wayside", "7731800115901");
        assert_eq!(w["state"], "sw1=reverse sig1=stop");
        assert_eq!(w["msgs"], 2);
        assert!(w["changed"].as_u64().is_some());
        assert_eq!(find("remote", "1d4419")["state"], "granted 6");
        assert_eq!(find("remote", "a38073")["base"], "185872");
        // The located base is exported with the other positioned entities.
        assert!(export_geojson(&d).contains("-93.6"));
    }
}
