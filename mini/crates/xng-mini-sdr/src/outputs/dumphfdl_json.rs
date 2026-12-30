//! dumphfdl `decoded:json` output (FEED-2.2): re-encode xng HFDL messages
//! into the `{hfdl:{…,lpdu:{…,hfnpdu:{…}}}}` object dumphfdl emits, so the
//! Airframes HFDL ingest (`feed.airframes.io:5556`, newline-delimited JSON
//! over TCP) takes them natively.
//!
//! Kinds emitted:
//! - ACARS (HFNPDU 0xFF "Enveloped data", the libacars `acars` object), with
//!   the MPDU/LPDU addressing from the transient `core.link` field stashed by
//!   `xng_mode_hfdl::to_message`;
//! - performance data (HFNPDU 0xD1, 209), which carries the flight id and the
//!   aircraft position;
//! - frequency data (HFNPDU 0xD5, 213): position, flight id and the
//!   frequencies the aircraft listens on and hears each station on, inside
//!   the logon LPDU that carried it;
//! - logons, logon confirms, logoffs and logon denials (the LPDU alone);
//! - system table parts and requests, delayed echoes, HFNPDUs and LPDUs of
//!   types dumphfdl only names, and data LPDUs whose HFNPDU did not parse;
//! - squitters (`spdu`), with each station's frequencies in use.
//!
//! The same object is what `--hfdl-output` and `--udp` send
//! (`outputs::hfdl_output`), for software built around dumphfdl such as HFDL
//! Observer. It was compared field by field with dumphfdl 1.7.0 on the same
//! recordings; what differs is listed in docs/notes/HFDL.md.
//!
//! Frequencies are named from the system table (the built-in one, or a newer
//! one heard on the air); IDs it does not know are left out, as dumphfdl
//! leaves out `freq` it cannot name and the ingest requires it.
//!
//! Field names follow dumphfdl 1.x. `sig_level`, `noise_level`, `freq_skew`, `slot`
//! and `bit_rate` are always present because the ingest's model requires
//! them (HFDL Observer also computes `sig_level - noise_level` unguarded).

use serde_json::{json, Map, Value};
use xng_types::{Message, MessageBody, Mode};

use super::dumpvdl2_json::{libacars_object, signal_levels};

/// Render an HFDL message as one dumphfdl `decoded:json` object, stamping
/// `station` as `hfdl.station` (dumphfdl `--station-id`, the ident the
/// Airframes ingest credits). `None` for kinds that aren't sent.
pub fn format_dumphfdl(msg: &Message, station: Option<&str>) -> Option<Value> {
    if msg.mode != Mode::Hfdl {
        return None;
    }
    let slot;
    let (frame_key, frame, bps) = match &msg.body {
        MessageBody::Acars(core) => {
            let link = core.link.as_ref()?;
            let hfnpdu = json!({
                "err": false,
                "type": { "id": 255, "name": "Enveloped data" },
                "acars": Value::Object(libacars_object(msg, core)),
            });
            let who = link.get("who")?;
            let bps = link
                .get("bps")
                .and_then(Value::as_u64)
                .or_else(|| who_bps(who));
            slot = slot_of(link);
            ("lpdu", lpdu(who, Some(hfnpdu))?, bps)
        }
        MessageBody::Hfdl { kind, details } => {
            let bps = details.get("bps").and_then(Value::as_u64);
            slot = slot_of(details);
            let with_hfnpdu = |hfnpdu: Value| -> Option<(&'static str, Value, Option<u64>)> {
                let who = details.get("who")?;
                Some((
                    "lpdu",
                    lpdu(who, Some(hfnpdu))?,
                    bps.or_else(|| who_bps(who)),
                ))
            };
            match kind.as_str() {
                "systable-partial" => with_hfnpdu(json!({
                    "err": false,
                    "type": { "id": 208, "name": "System table (partial)" },
                    "version": details.get("version")?,
                    "systable_partial": {
                        "part_num": details.get("seq")?.as_u64()? + 1,
                        "parts_cnt": details.get("total")?,
                    },
                }))?,
                "systable-request" => with_hfnpdu(json!({
                    "err": false,
                    "type": { "id": 210, "name": "System table request" },
                    "request_data": details.get("request_data")?,
                }))?,
                "delayed-echo" => with_hfnpdu(json!({
                    "err": false,
                    "type": { "id": 222, "name": "Delayed echo" },
                }))?,
                // An HFNPDU type dumphfdl has no parser for either.
                "hfnpdu" => with_hfnpdu(json!({
                    "err": false,
                    "type": { "id": details.get("type")?, "name": "unknown" },
                }))?,
                // A data LPDU whose HFNPDU did not parse: the LPDU, with the
                // HFNPDU marked in error as dumphfdl marks it.
                "unnumbered-data" => with_hfnpdu(json!({ "err": true }))?,
                // An LPDU type dumphfdl has no parser for either.
                "lpdu" => {
                    let who = details.get("who")?;
                    let (src, dst) = addresses(who, false)?;
                    let l = json!({
                        "err": false,
                        "src": src,
                        "dst": dst,
                        "type": lpdu_type(details.get("type")?.as_u64()?),
                    });
                    ("lpdu", l, bps.or_else(|| who_bps(who)))
                }
                "performance-data" => {
                    let who = details.get("who")?;
                    (
                        "lpdu",
                        lpdu(who, Some(performance_data(details)?))?,
                        bps.or_else(|| who_bps(who)),
                    )
                }
                "frequency-data" => {
                    let who = details.get("who")?;
                    (
                        "lpdu",
                        lpdu(who, Some(frequency_data(details)?))?,
                        bps.or_else(|| who_bps(who)),
                    )
                }
                "logon-request" | "logon-resume" | "logon-confirm" | "logoff-request"
                | "logon-denied" => {
                    // A logon that carried an HFNPDU is sent as that
                    // HFNPDU's record (frequency data), which names the LPDU.
                    if details.get("hfnpdu_follows").and_then(Value::as_bool) == Some(true) {
                        return None;
                    }
                    let who = details.get("who")?;
                    (
                        "lpdu",
                        logon_lpdu(kind, details, who)?,
                        bps.or_else(|| who_bps(who)),
                    )
                }
                "squitter" => ("spdu", squitter(details)?, bps),
                // The records below exist only when asked for
                // (--hfdl-mpdus, --hfdl-corrupted-pdus).
                "mpdu" => ("mpdu", mpdu(details.get("who")?)?, bps),
                // A PDU that failed its checksum or was cut short. Which of
                // the two PDU kinds it is comes from its first bit, as in
                // dumphfdl.
                "pdu-error" => match details.get("pdu").and_then(Value::as_str)? {
                    "spdu" => ("spdu", json!({ "err": true }), bps),
                    "mpdu" => ("mpdu", json!({ "err": true }), bps),
                    _ => return None,
                },
                "lpdu-error" => ("lpdu", json!({ "err": true }), bps),
                _ => return None,
            }
        }
        _ => return None,
    };

    let ts = msg.timestamp;
    let (sig_level, noise_level, freq_skew) = signal_levels(msg);
    let mut hfdl = json!({
        "app": { "name": "xng", "ver": env!("CARGO_PKG_VERSION") },
        "t": { "sec": ts.timestamp(), "usec": ts.timestamp_subsec_micros() },
        "freq": msg.frequency_hz,
        "bit_rate": bps.unwrap_or(0),
        "sig_level": sig_level,
        "noise_level": noise_level,
        "freq_skew": freq_skew,
        // dumphfdl's "S"/"D" (single/double slot), from the burst's M1
        // sequence. The ingest requires the field: "-" when the message did
        // not come from a burst (an external decoder, a test).
        "slot": slot.unwrap_or("-"),
    });
    hfdl[frame_key] = frame;
    if let Some(st) = station {
        hfdl["station"] = json!(st);
    }
    Some(json!({ "hfdl": hfdl }))
}

/// dumphfdl's `mpdu` object (its `--output-mpdus`): a downlink names its
/// aircraft and ground station, an uplink every aircraft it addresses with
/// the number of LPDUs for each.
fn mpdu(who: &Value) -> Option<Value> {
    let gs_id = who.get("gs_id")?.as_u64()?;
    let mut gs = json!({ "type": "Ground station", "id": gs_id });
    if let Some(name) = who.get("gs_name").and_then(Value::as_str) {
        gs["name"] = json!(name);
    }
    let aircraft = |id: &Value, icao: Option<&Value>| {
        let mut ac = json!({ "type": "Aircraft", "id": id });
        if let Some(icao) = icao.and_then(Value::as_str) {
            ac["ac_info"] = json!({ "icao": icao });
        }
        ac
    };
    match who.get("dir").and_then(Value::as_str)? {
        "downlink" => Some(json!({
            "err": false,
            "src": aircraft(who.get("aircraft_id")?, who.get("icao")),
            "dst": gs,
        })),
        "uplink" => {
            let dsts: Vec<Value> = who
                .get("aircraft")?
                .as_array()?
                .iter()
                .filter_map(|a| {
                    Some(json!({
                        "dst": aircraft(a.get("aircraft_id")?, a.get("icao")),
                        "lpdu_cnt": a.get("lpdus")?,
                    }))
                })
                .collect();
            Some(json!({ "err": false, "src": gs, "dsts": dsts }))
        }
        _ => None,
    }
}

/// The burst's slot type ("S"/"D") when the demodulator stamped it.
fn slot_of(d: &Value) -> Option<&'static str> {
    match d.get("slot").and_then(Value::as_str)? {
        "S" => Some("S"),
        "D" => Some("D"),
        _ => None,
    }
}

/// An LPDU that names its aircraft by ICAO address itself (the logon family).
fn is_logon_type(id: u64) -> bool {
    !matches!(id, 0x0D | 0x1D)
}

/// dumphfdl `src`/`dst` entities from the parser's `who`
/// (`{dir, gs_id, gs_name, aircraft_id, aircraft[]?, icao?}`). When
/// `cached_icao` is set and the aircraft's ICAO address is known from an
/// earlier logon, it goes inside the aircraft entity as `ac_info`, where
/// dumphfdl puts what its aircraft cache knows.
fn addresses(who: &Value, cached_icao: bool) -> Option<(Value, Value)> {
    let gs_id = who.get("gs_id")?.as_u64()?;
    let mut gs = json!({ "type": "Ground station", "id": gs_id });
    if let Some(name) = who.get("gs_name").and_then(Value::as_str) {
        gs["name"] = json!(name);
    }
    let mut ac = json!({ "type": "Aircraft" });
    let uplink = match who.get("dir").and_then(Value::as_str)? {
        "downlink" => false,
        "uplink" => true,
        _ => return None,
    };
    // The LPDU's own aircraft; an uplink from before the parser named it is
    // unambiguous only when the MPDU addressed one aircraft.
    let id = who.get("aircraft_id").and_then(Value::as_u64).or_else(|| {
        match who.get("aircraft").and_then(Value::as_array) {
            Some(list) if uplink && list.len() == 1 => {
                list[0].get("aircraft_id").and_then(Value::as_u64)
            }
            _ => None,
        }
    });
    match id {
        Some(id) => ac["id"] = json!(id),
        None if !uplink => return None,
        None => {}
    }
    if cached_icao {
        if let Some(icao) = who.get("icao").and_then(Value::as_str) {
            ac["ac_info"] = json!({ "icao": icao });
        }
    }
    Some(if uplink { (gs, ac) } else { (ac, gs) })
}

fn who_bps(who: &Value) -> Option<u64> {
    who.get("bps").and_then(Value::as_u64)
}

/// The LPDU for an HFNPDU: its addressing from `who` and the LPDU type
/// (unnumbered data unless the HFNPDU came inside a logon). A logon names its
/// aircraft in the LPDU's own `ac_info`; for data LPDUs the ICAO address,
/// when a logon confirm was heard, is in the aircraft entity.
fn lpdu(who: &Value, hfnpdu: Option<Value>) -> Option<Value> {
    let type_id = who.get("lpdu_type").and_then(Value::as_u64).unwrap_or(0x0D);
    let logon = is_logon_type(type_id);
    let (src, dst) = addresses(who, !logon)?;
    let mut l = json!({
        "err": false,
        "src": src,
        "dst": dst,
        "type": lpdu_type(type_id),
    });
    if logon {
        if let Some(icao) = who.get("icao").and_then(Value::as_str) {
            l["ac_info"] = json!({ "icao": icao });
        }
    }
    if let Some(h) = hfnpdu {
        l["hfnpdu"] = h;
    }
    Some(l)
}

fn lpdu_type(id: u64) -> Value {
    let name = u8::try_from(id)
        .ok()
        .and_then(xng_mode_hfdl::pdu::lpdu_type_name)
        .unwrap_or("unknown");
    json!({ "id": id, "name": name })
}

/// Logon, logon confirm, logoff and logon denied LPDUs, as dumphfdl writes
/// them: the aircraft in `ac_info`, plus the assigned aircraft ID or the
/// reason.
fn logon_lpdu(kind: &str, d: &Value, who: &Value) -> Option<Value> {
    let (src, dst) = addresses(who, false)?;
    let type_id = match kind {
        "logon-request" => d.get("lpdu_type").and_then(Value::as_u64).unwrap_or(0x8F),
        "logon-resume" => 0x4F,
        "logon-confirm" => d.get("lpdu_type").and_then(Value::as_u64).unwrap_or(0x9F),
        "logoff-request" => 0x3F,
        _ => 0x2F,
    };
    let mut l = json!({
        "err": false,
        "src": src,
        "dst": dst,
        "type": lpdu_type(type_id),
    });
    if let Some(icao) = d.get("icao").and_then(Value::as_str) {
        l["ac_info"] = json!({ "icao": icao });
    }
    if let Some(id) = d.get("assigned_id") {
        l["assigned_ac_id"] = id.clone();
    }
    if let Some(code) = d.get("reason") {
        let mut reason = json!({ "code": code });
        if let Some(text) = d.get("reason_text") {
            reason["descr"] = text.clone();
        }
        l["reason"] = reason;
    }
    Some(l)
}

/// `pos` with six decimals, as dumphfdl prints it (well under the 20-bit
/// field's resolution; the parser's f32 would otherwise print as noise).
fn position(lat: &Value, lon: &Value) -> Value {
    let r = |v: &Value| v.as_f64().map(|x| (x * 1e6).round() / 1e6);
    json!({ "lat": r(lat), "lon": r(lon) })
}

fn ground_station(id: &Value) -> Value {
    let mut gs = json!({ "type": "Ground station", "id": id });
    if let Some(name) = id
        .as_u64()
        .and_then(|i| u8::try_from(i).ok())
        .and_then(xng_mode_hfdl::pdu::gs_name)
    {
        gs["name"] = json!(name);
    }
    gs
}

/// HFNPDU 213 (frequency data) in dumphfdl's field names.
fn frequency_data(d: &Value) -> Option<Value> {
    let mut h = json!({
        "err": false,
        "type": { "id": 213, "name": "Frequency data" },
    });
    if let Some(f) = d
        .get("flight")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty())
    {
        h["flight_id"] = json!(f);
    }
    if d.get("position").is_some() {
        if let (Some(lat), Some(lon)) = (d.get("lat"), d.get("lon")) {
            h["pos"] = position(lat, lon);
        }
    }
    if let Some(utc) = d.get("utc") {
        h["utc_time"] = utc.clone();
    }
    let freq_data: Vec<Value> = d
        .get("freq_data")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|f| {
                    Some(json!({
                        "gs": ground_station(f.get("gs_id")?),
                        "listening_on_freqs": f.get("listening_on_freqs").cloned().unwrap_or(json!([])),
                        "heard_on_freqs": f.get("heard_on_freqs").cloned().unwrap_or(json!([])),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    h["freq_data"] = json!(freq_data);
    Some(h)
}

/// The squitter (SPDU) in dumphfdl's field names.
fn squitter(d: &Value) -> Option<Value> {
    let gs_id = d.get("gs_id")?;
    let gs_status: Vec<Value> = d
        .get("gs_status")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|s| {
                    Some(json!({
                        "gs": ground_station(s.get("gs_id")?),
                        "utc_sync": s.get("utc_sync").and_then(Value::as_bool).unwrap_or(false),
                        "freqs": s.get("freqs").cloned().unwrap_or(json!([])),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    // dumphfdl writes the change note as text.
    let change_note = match d.get("change_note").and_then(Value::as_u64).unwrap_or(0) {
        0 => "None",
        1 => "Channel down",
        2 => "Upcoming frequency change",
        _ => "Ground station down",
    };
    Some(json!({
        "err": false,
        "src": ground_station(gs_id),
        "spdu_version": d.get("spdu_version").cloned().unwrap_or(json!(0)),
        "rls": d.get("rls_in_use").cloned().unwrap_or(json!(false)),
        "iso": d.get("iso8208_supported").cloned().unwrap_or(json!(false)),
        "change_note": change_note,
        "frame_index": d.get("frame_index")?.clone(),
        "frame_offset": d.get("frame_offset")?.clone(),
        "min_priority": d.get("min_priority").cloned().unwrap_or(json!(0)),
        "systable_version": d.get("systable_version")?.clone(),
        "gs_status": gs_status,
    }))
}

/// HFNPDU 209 (performance data) in dumphfdl's field names, from the xng
/// `performance-data` details.
fn performance_data(d: &Value) -> Option<Value> {
    let mut h = Map::new();
    h.insert("err".into(), json!(false));
    h.insert(
        "type".into(),
        json!({ "id": 209, "name": "Performance data" }),
    );
    h.insert("version".into(), d.get("version")?.clone());
    h.insert("flight_leg_num".into(), d.get("flight_leg")?.clone());
    if let Some(f) = d
        .get("flight")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty())
    {
        h.insert("flight_id".into(), json!(f));
    }
    // Only a real fix (the parser adds `position` when lat/lon are valid).
    if d.get("position").is_some() {
        if let (Some(lat), Some(lon)) = (d.get("lat"), d.get("lon")) {
            h.insert("pos".into(), position(lat, lon));
        }
    }
    if let Some(utc) = d.get("utc") {
        h.insert("time".into(), utc.clone());
    }
    if let Some(gs) = d.get("gs_id") {
        h.insert("gs".into(), ground_station(gs));
    }
    // The frequency the aircraft is on. dumphfdl writes `id` as a one-bit
    // mask of the frequency ID (1 << id); readers of its JSON get the same.
    if let Some(id) = d.get("freq_id").and_then(Value::as_u64).filter(|&i| i < 32) {
        let mut f = json!({ "id": 1u64 << id });
        if let Some(khz) = d.get("freq").and_then(Value::as_f64) {
            f["freq"] = json!(khz);
        }
        h.insert("frequency".into(), f);
    }
    if let Some(c) = d.get("freq_search_cnt") {
        h.insert("freq_search_cnt".into(), c.clone());
    }
    if let Some(c) = d.get("hfdl_disabled_duration") {
        h.insert(
            "hfdl_disabled_duration".into(),
            json!({ "this_leg": c.get("cur_leg"), "prev_leg": c.get("prev_leg") }),
        );
    }
    if let (Some(rx), Some(rx_err), Some(tx), Some(delivered)) = (
        d.get("mpdus_rx"),
        d.get("mpdus_rx_errs"),
        d.get("mpdus_tx"),
        d.get("mpdus_delivered"),
    ) {
        h.insert(
            "pdu_stats".into(),
            json!({
                "mpdus_rx_ok_cnt": rx,
                "mpdus_rx_err_cnt": rx_err,
                "mpdus_tx_cnt": tx,
                "mpdus_delivered_cnt": delivered,
                "spdus_rx_ok_cnt": d.get("spdus_rx"),
                "spdus_missed_cnt": d.get("spdus_rx_errs"),
            }),
        );
    }
    if let Some(code) = d.get("freq_change_code") {
        h.insert(
            "last_freq_change_cause".into(),
            json!({
                "code": code,
                "descr": d.get("freq_change_cause").and_then(Value::as_str).unwrap_or("unknown"),
            }),
        );
    }
    Some(Value::Object(h))
}
