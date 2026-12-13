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

use crate::outputs::dumpvdl2_json::{libacars_object, signal_levels};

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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use xng_types::*;

    fn prov() -> Provenance {
        Provenance {
            station: StationIdentity::new("XX-TEST"),
            app: AppInfo::xng(),
            sdr: None,
            channel: None,
        }
    }

    fn msg(body: MessageBody) -> Message {
        Message {
            mode: Mode::Hfdl,
            timestamp: Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap(),
            frequency_hz: 8_927_000,
            signal: SignalQuality {
                rssi_db: Some(-23.14),
                snr_db: Some(12.0),
                ..Default::default()
            },
            decode: DecodeQuality {
                crc_ok: true,
                fec_corrected: None,
                errors: Some(0),
            },
            body,
            raw: None,
            source: prov(),
        }
    }

    #[test]
    fn xng_format_keeps_the_link_addressing() {
        let link = json!({
            "who": { "dir": "downlink", "gs_id": 7, "gs_name": "Agana, Guam", "aircraft_id": 56, "icao": "A1B2C3", "lpdu_type": 0x1D },
            "bps": 1800,
            "slot": "D",
        });
        let core = AcarsCore { label: "H1".into(), text: "#M1BPOS".into(), link: Some(link.clone()), ..Default::default() };
        let b = crate::outputs::airframes_quic::xng_payload(&msg(MessageBody::Acars(core)), "st-1").unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["link"], link, "direction, ground station and aircraft id travel with the message");
        assert_eq!(v["message"]["body"]["label"], "H1");
        // Without a link, no key.
        let core = AcarsCore { label: "H1".into(), ..Default::default() };
        let b = crate::outputs::airframes_quic::xng_payload(&msg(MessageBody::Acars(core)), "st-1").unwrap();
        assert!(serde_json::from_slice::<Value>(&b).unwrap().get("link").is_none());
    }

    #[test]
    fn acars_downlink_matches_dumphfdl_shape() {
        let core = AcarsCore {
            mode: '2',
            tail: Some("N12345".into()),
            label: "H1".into(),
            block_id: Some('5'),
            ack: None,
            flight: Some("UA0001".into()),
            msg_num: Some("D01A".into()),
            text: "#M1BPOS".into(),
            link: Some(json!({
                "who": { "dir": "downlink", "gs_id": 7, "gs_name": "Agana, Guam", "aircraft_id": 56, "icao": "A1B2C3", "lpdu_type": 0x1D },
                "bps": 1800,
                "slot": "D",
            })),
            ..Default::default()
        };
        let v = format_dumphfdl(&msg(MessageBody::Acars(core)), Some("XX-TEST-HFDL")).unwrap();
        let h = &v["hfdl"];
        assert_eq!(h["station"], "XX-TEST-HFDL");
        assert_eq!(h["freq"], 8_927_000);
        assert_eq!(h["bit_rate"], 1800);
        assert_eq!(h["slot"], "D");
        assert_eq!(h["sig_level"], -23.1);
        assert_eq!(h["noise_level"], -35.1, "rssi - snr");
        assert_eq!(h["freq_skew"], 0.0);
        assert_eq!(h["t"]["sec"], 1_795_348_800);
        let l = &h["lpdu"];
        assert_eq!(l["err"], false);
        // The ICAO address known from a logon goes in the aircraft entity,
        // where dumphfdl puts what its aircraft cache knows.
        assert_eq!(
            l["src"],
            json!({ "type": "Aircraft", "id": 56, "ac_info": { "icao": "A1B2C3" } })
        );
        assert_eq!(l["dst"]["type"], "Ground station");
        assert_eq!(l["dst"]["id"], 7);
        assert!(l.get("ac_info").is_none());
        assert_eq!(
            l["type"],
            json!({ "id": 29, "name": "Unnumbered ack'ed data" })
        );
        let n = &l["hfnpdu"];
        assert_eq!(n["type"]["id"], 255);
        let a = &n["acars"];
        assert_eq!(a["reg"], ".N12345");
        assert_eq!(a["label"], "H1");
        assert_eq!(a["flight"], "UA0001");
        assert_eq!(a["msg_num"], "D01");
        assert_eq!(a["msg_num_seq"], "A");
        assert_eq!(a["msg_text"], "#M1BPOS");
        assert_eq!(a["ack"], "!");
    }

    #[test]
    fn uplink_puts_ground_station_first() {
        let core = AcarsCore {
            mode: '2',
            label: "SA".into(),
            link: Some(json!({
                "who": { "dir": "uplink", "gs_id": 3, "aircraft": [{ "aircraft_id": 12, "lpdus": 1 }] },
                "bps": 600,
            })),
            ..Default::default()
        };
        let v = format_dumphfdl(&msg(MessageBody::Acars(core)), None).unwrap();
        let l = &v["hfdl"]["lpdu"];
        assert_eq!(l["src"]["type"], "Ground station");
        assert_eq!(l["dst"], json!({ "type": "Aircraft", "id": 12 }));
        assert!(v["hfdl"].get("station").is_none());
        assert_eq!(v["hfdl"]["slot"], "-", "not from a burst");
    }

    #[test]
    fn performance_data_carries_flight_and_position() {
        let details = json!({
            "flight": "QF0012", "lat": -33.9, "lon": 151.2,
            "utc": { "hour": 11, "min": 59, "sec": 30 },
            "version": 1, "flight_leg": 2, "gs_id": 7,
            "freq_search_cnt": { "prev_leg": 0, "cur_leg": 3 },
            "position": { "lat": -33.9, "lon": 151.2 },
            "who": { "dir": "downlink", "gs_id": 7, "aircraft_id": 9 },
        });
        let m = msg(MessageBody::Hfdl {
            kind: "performance-data".into(),
            details,
        });
        let v = format_dumphfdl(&m, Some("S")).unwrap();
        let n = &v["hfdl"]["lpdu"]["hfnpdu"];
        assert_eq!(n["type"]["id"], 209);
        assert_eq!(n["flight_id"], "QF0012");
        assert_eq!(n["flight_leg_num"], 2);
        assert_eq!(n["pos"], json!({ "lat": -33.9, "lon": 151.2 }));
        assert_eq!(n["time"]["min"], 59);
        assert_eq!(n["freq_search_cnt"]["cur_leg"], 3);
    }

    /// A full performance record through the parser, against the fields
    /// dumphfdl 1.7.0 writes for it.
    #[test]
    fn performance_data_statistics_match_dumphfdl() {
        use xng_mode_hfdl::pdu::{build_lpdu_hfnpdu, build_mpdu_downlink};
        let mut h = vec![0u8; 47];
        h[0] = 0xFF;
        h[1] = 0xD1;
        h[2..8].copy_from_slice(b"TAM383");
        h[15] = 2; // version
        h[16] = 203; // flight leg
        h[17] = 4; // Riverhead
        h[18] = 1; // frequency ID 1 = 17919 kHz
        h[19..21].copy_from_slice(&0u16.to_le_bytes()); // searches, previous leg
        h[21..23].copy_from_slice(&10u16.to_le_bytes()); // searches, this leg
        h[23..25].copy_from_slice(&3410u16.to_le_bytes()); // disabled, previous leg
        h[25..27].copy_from_slice(&0u16.to_le_bytes()); // disabled, this leg
        h[27..31].copy_from_slice(&[0, 0, 8, 76]); // received: 1800, 1200, 600, 300
        h[31..35].copy_from_slice(&[0, 0, 2, 5]); // received in error
        h[35..37].copy_from_slice(&99u16.to_le_bytes()); // squitters received
        h[37] = 3; // squitters missed
        h[38..42].copy_from_slice(&[0, 0, 0, 7]); // sent
        h[42..46].copy_from_slice(&[0, 0, 0, 7]); // delivered
        h[46] = 7; // no change
        let out = render(&build_mpdu_downlink(4, 181, &[build_lpdu_hfnpdu(&h)]));
        assert_eq!(out.len(), 1);
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["type"], json!({ "id": 13, "name": "Unnumbered data" }));
        assert_eq!(l["src"], json!({ "type": "Aircraft", "id": 181 }));
        let n = &l["hfnpdu"];
        assert_eq!(n["flight_id"], "TAM383");
        assert_eq!(n["flight_leg_num"], 203);
        assert_eq!(
            n["gs"],
            json!({ "type": "Ground station", "id": 4, "name": "Riverhead, New York" })
        );
        // dumphfdl writes the ID as a one-bit mask.
        assert_eq!(n["frequency"], json!({ "id": 2, "freq": 17919.0 }));
        assert_eq!(
            n["freq_search_cnt"],
            json!({ "cur_leg": 10, "prev_leg": 0 })
        );
        assert_eq!(
            n["hfdl_disabled_duration"],
            json!({ "this_leg": 0, "prev_leg": 3410 })
        );
        assert_eq!(
            n["pdu_stats"],
            json!({
                "mpdus_rx_ok_cnt": { "300bps": 76, "600bps": 8, "1200bps": 0, "1800bps": 0 },
                "mpdus_rx_err_cnt": { "300bps": 5, "600bps": 2, "1200bps": 0, "1800bps": 0 },
                "mpdus_tx_cnt": { "300bps": 7, "600bps": 0, "1200bps": 0, "1800bps": 0 },
                "mpdus_delivered_cnt": { "300bps": 7, "600bps": 0, "1200bps": 0, "1800bps": 0 },
                "spdus_rx_ok_cnt": 99,
                "spdus_missed_cnt": 3,
            })
        );
        assert_eq!(
            n["last_freq_change_cause"],
            json!({ "code": 7, "descr": "No change" })
        );
    }

    /// An uplink to several aircraft: every LPDU names its own destination,
    /// and a logon confirm (8 octets, the last three unused) is one record.
    #[test]
    fn uplink_lpdus_name_their_own_aircraft() {
        let rev = |x: u8| x.reverse_bits();
        let mut confirm = vec![0x9F, rev(0xA9), rev(0xB2), rev(0x7C), 224, 0, 0, 0];
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&confirm);
        confirm.extend(fcs.to_le_bytes());
        let mut data = vec![0x0D, 0xFF, 0xDE];
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&data);
        data.extend(fcs.to_le_bytes());
        // Uplink MPDU header: two aircraft, one LPDU each.
        let mut p = vec![0x01 | 1 << 4, 4];
        p.extend([255, 1 << 4, (confirm.len() - 1) as u8]);
        p.extend([92, 1 << 4, (data.len() - 1) as u8]);
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&p);
        p.extend(fcs.to_le_bytes());
        p.extend(&confirm);
        p.extend(&data);
        let out = render(&p);
        assert_eq!(out.len(), 2, "{out:#?}");
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["type"]["name"], "Logon confirm");
        assert_eq!(l["dst"], json!({ "type": "Aircraft", "id": 255 }));
        assert_eq!(l["ac_info"]["icao"], "A9B27C");
        assert_eq!(l["assigned_ac_id"], 224);
        assert!(l.get("hfnpdu").is_none());
        let l = &out[1]["hfdl"]["lpdu"];
        assert_eq!(l["dst"], json!({ "type": "Aircraft", "id": 92 }));
        assert_eq!(
            l["hfnpdu"]["type"],
            json!({ "id": 222, "name": "Delayed echo" })
        );
    }

    /// A data LPDU with a valid checksum whose contents are not an HFNPDU is
    /// still a record: the LPDU, its HFNPDU in error.
    #[test]
    fn unparsed_data_lpdu_keeps_its_envelope() {
        use xng_mode_hfdl::pdu::build_mpdu_downlink;
        let mut lpdu = vec![0x0D, 0x12, 0x34];
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&lpdu);
        lpdu.extend(fcs.to_le_bytes());
        let out = render(&build_mpdu_downlink(4, 77, &[lpdu]));
        assert_eq!(out.len(), 1, "{out:#?}");
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["src"], json!({ "type": "Aircraft", "id": 77 }));
        assert_eq!(l["type"]["id"], 13);
        assert_eq!(l["hfnpdu"], json!({ "err": true }));
    }

    #[test]
    fn other_kinds_and_modes_are_not_sent() {
        let m = msg(MessageBody::Hfdl {
            kind: "systable-partial".into(),
            details: json!({}),
        });
        assert!(format_dumphfdl(&m, None).is_none());
        let mut m = msg(MessageBody::Acars(AcarsCore::default()));
        assert!(format_dumphfdl(&m, None).is_none(), "no link wrapper");
        m.mode = Mode::Vdl2;
        assert!(format_dumphfdl(&m, None).is_none());
    }

    /// Decode real-layout PDUs with the HFDL parser and render them, as the
    /// receiver does.
    fn render(payload: &[u8]) -> Vec<Value> {
        let mut parser = xng_mode_hfdl::pdu::PduParser::new();
        parser
            .parse(payload, 300)
            .iter()
            .map(|e| xng_mode_hfdl::to_message(e, 8_977_000, -23.0, prov()))
            .filter_map(|m| format_dumphfdl(&m, Some("XX-TEST-HFDL")))
            .collect()
    }

    #[test]
    fn squitter_matches_dumphfdl_spdu() {
        let mut p = xng_mode_hfdl::pdu::build_spdu(7, 1069, 52)[..64].to_vec();
        // Shannon in use on ID 2; Canarias (17) on IDs 0 and 2.
        p[54] = (p[54] & 0x0F) | 0b0100 << 4;
        p[57] = 0x80 | 17;
        p[58] = 0b101;
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&p);
        p.extend(fcs.to_le_bytes());
        let out = render(&p);
        assert_eq!(out.len(), 1);
        let h = &out[0]["hfdl"];
        assert!(h.get("lpdu").is_none());
        assert_eq!(h["bit_rate"], 300);
        let s = &h["spdu"];
        assert_eq!(
            s["src"],
            json!({ "type": "Ground station", "id": 7, "name": "Shannon, Ireland" })
        );
        assert_eq!(s["systable_version"], 52);
        assert_eq!(s["frame_index"], 1069);
        // dumphfdl's names for these three.
        assert_eq!(s["rls"], false);
        assert_eq!(s["iso"], false);
        assert_eq!(s["change_note"], "None");
        assert_eq!(
            s["gs_status"][0]["freqs"],
            json!([{ "id": 2, "freq": 8942.0 }])
        );
        assert_eq!(s["gs_status"][1]["gs"]["id"], 17);
        assert_eq!(s["gs_status"][1]["utc_sync"], true);
        assert_eq!(
            s["gs_status"][1]["freqs"],
            json!([{ "id": 0, "freq": 21955.0 }, { "id": 2, "freq": 13303.0 }])
        );
    }

    #[test]
    fn frequency_data_inside_a_logon_is_one_record() {
        use xng_mode_hfdl::pdu::build_mpdu_downlink;
        let rev = |x: u8| x.reverse_bits();
        let mut lpdu = vec![0x4F, rev(0x89), rev(0x64), rev(0x06), 0xFF, 0xD5];
        lpdu.extend_from_slice(b"ETD75F");
        // 47.0, 19.0 in 20-bit units of 180/2^19 degrees, then 09:34:42.
        let enc = |deg: f64| ((deg / 180.0 * (1u32 << 19) as f64).round() as i32 as u32) & 0xFFFFF;
        let (lat, lon) = (enc(47.0), enc(19.0));
        lpdu.push((lat & 0xFF) as u8);
        lpdu.push(((lat >> 8) & 0xFF) as u8);
        lpdu.push(((lat >> 16) & 0x0F) as u8 | ((lon & 0x0F) as u8) << 4);
        lpdu.push(((lon >> 4) & 0xFF) as u8);
        lpdu.push(((lon >> 12) & 0xFF) as u8);
        lpdu.extend_from_slice(&((9u16 * 3600 + 34 * 60 + 42) / 2).to_le_bytes());
        // Reykjavik: listening on IDs 0 and 2, heard on 2.
        lpdu.extend_from_slice(&[3, 0b100, 0, 0b0101 << 4, 0, 0]);
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&lpdu);
        lpdu.extend(fcs.to_le_bytes());
        let out = render(&build_mpdu_downlink(3, 0xFF, &[lpdu]));
        assert_eq!(
            out.len(),
            1,
            "the logon is sent as its frequency data: {out:#?}"
        );
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["type"], json!({ "id": 0x4F, "name": "Logon resume" }));
        assert_eq!(l["ac_info"]["icao"], "896406");
        assert_eq!(l["src"], json!({ "type": "Aircraft", "id": 255 }));
        let n = &l["hfnpdu"];
        assert_eq!(n["type"]["id"], 213);
        assert_eq!(n["flight_id"], "ETD75F");
        assert!((n["pos"]["lat"].as_f64().unwrap() - 47.0).abs() < 0.001);
        assert_eq!(n["utc_time"], json!({ "hour": 9, "min": 34, "sec": 42 }));
        let gs = &n["freq_data"][0];
        assert_eq!(gs["gs"]["name"], "Reykjavik, Iceland");
        assert_eq!(
            gs["listening_on_freqs"],
            json!([{ "id": 0, "freq": 17985.0 }, { "id": 2, "freq": 11184.0 }])
        );
        assert_eq!(gs["heard_on_freqs"], json!([{ "id": 2, "freq": 11184.0 }]));
    }

    #[test]
    fn logon_confirm_and_logoff() {
        use xng_mode_hfdl::pdu::{
            build_lpdu_logon_confirm, build_mpdu_downlink, build_mpdu_uplink,
        };
        let out = render(&build_mpdu_uplink(
            3,
            0xFF,
            &[build_lpdu_logon_confirm(0x0201D6, 16)],
        ));
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["type"], json!({ "id": 0x9F, "name": "Logon confirm" }));
        assert_eq!(l["src"]["type"], "Ground station");
        assert_eq!(l["ac_info"]["icao"], "0201D6");
        assert_eq!(l["assigned_ac_id"], 16);
        assert!(l.get("hfnpdu").is_none());

        let rev = |x: u8| x.reverse_bits();
        let mut body = vec![0x3F, rev(0x4B), rev(0xB1), rev(0x0C), 0x06];
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&body);
        body.extend(fcs.to_le_bytes());
        let out = render(&build_mpdu_downlink(7, 0x20, &[body]));
        let l = &out[0]["hfdl"]["lpdu"];
        assert_eq!(l["type"]["name"], "Logoff request");
        assert_eq!(l["ac_info"]["icao"], "4BB10C");
        assert_eq!(l["reason"], json!({ "code": 6, "descr": "Other" }));
    }
}
