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
//! - squitters (`spdu`), with each station's frequencies in use.
//!
//! Frequencies are named from the system table (the built-in one, or a newer
//! one heard on the air); IDs it does not know are left out, as dumphfdl
//! leaves out `freq` it cannot name and the ingest requires it.
//!
//! Field names follow dumphfdl 1.x. `sig_level`, `noise_level`, `freq_skew`, `slot`
//! and `bit_rate` are always present because the ingest's model requires
//! them.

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
            ("lpdu", lpdu(who, Some(hfnpdu))?, bps)
        }
        MessageBody::Hfdl { kind, details } => {
            let bps = details.get("bps").and_then(Value::as_u64);
            match kind.as_str() {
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
        // dumphfdl's "S"/"D" (single/double slot). The ingest requires the
        // field; xng does not carry the slot setting yet, so "-" = unknown.
        "slot": "-",
    });
    hfdl[frame_key] = frame;
    if let Some(st) = station {
        hfdl["station"] = json!(st);
    }
    Some(json!({ "hfdl": hfdl }))
}

/// dumphfdl `src`/`dst` entities and `ac_info` from the parser's `who`
/// (`{dir, gs_id, gs_name, aircraft_id | aircraft[], icao?}`).
fn addresses(who: &Value) -> Option<(Value, Value, Option<Value>)> {
    let gs_id = who.get("gs_id")?.as_u64()?;
    let mut gs = json!({ "type": "Ground station", "id": gs_id });
    if let Some(name) = who.get("gs_name").and_then(Value::as_str) {
        gs["name"] = json!(name);
    }
    let ac_info = who
        .get("icao")
        .and_then(Value::as_str)
        .map(|icao| json!({ "icao": icao }));
    match who.get("dir").and_then(Value::as_str)? {
        "downlink" => {
            let ac = json!({ "type": "Aircraft", "id": who.get("aircraft_id")?.as_u64()? });
            Some((ac, gs, ac_info))
        }
        "uplink" => {
            // An uplink MPDU can address several aircraft; dumphfdl names the
            // LPDU's own destination. With one aircraft that is unambiguous.
            let id = match who.get("aircraft").and_then(Value::as_array) {
                Some(list) if list.len() == 1 => list[0].get("aircraft_id").and_then(Value::as_u64),
                _ => None,
            };
            let mut ac = json!({ "type": "Aircraft" });
            if let Some(id) = id {
                ac["id"] = json!(id);
            }
            Some((gs, ac, ac_info))
        }
        _ => None,
    }
}

fn who_bps(who: &Value) -> Option<u64> {
    who.get("bps").and_then(Value::as_u64)
}

/// The LPDU for an HFNPDU: its addressing from `who`, `ac_info` when the
/// aircraft's ICAO address is known, and the LPDU type (unnumbered data
/// unless the HFNPDU came inside a logon).
fn lpdu(who: &Value, hfnpdu: Option<Value>) -> Option<Value> {
    let (src, dst, ac_info) = addresses(who)?;
    let type_id = who.get("lpdu_type").and_then(Value::as_u64).unwrap_or(0x0D);
    let mut l = json!({
        "err": false,
        "src": src,
        "dst": dst,
        "type": lpdu_type(type_id),
    });
    if let Some(h) = hfnpdu {
        l["hfnpdu"] = h;
    }
    if let Some(ac) = ac_info {
        l["ac_info"] = ac;
    }
    Some(l)
}

fn lpdu_type(id: u64) -> Value {
    let name = u8::try_from(id)
        .ok()
        .and_then(xng_mode_hfdl::pdu::lpdu_type_name)
        .unwrap_or("Unknown");
    json!({ "id": id, "name": name })
}

/// Logon, logon confirm, logoff and logon denied LPDUs, as dumphfdl writes
/// them: the aircraft in `ac_info`, plus the assigned aircraft ID or the
/// reason.
fn logon_lpdu(kind: &str, d: &Value, who: &Value) -> Option<Value> {
    let (src, dst, _) = addresses(who)?;
    let type_id = match kind {
        "logon-request" => d.get("lpdu_type").and_then(Value::as_u64).unwrap_or(0x8F),
        "logon-resume" => 0x4F,
        "logon-confirm" => 0x9F,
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
            h["pos"] = json!({ "lat": lat, "lon": lon });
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
    Some(json!({
        "err": false,
        "src": ground_station(gs_id),
        "spdu_version": d.get("spdu_version").cloned().unwrap_or(json!(0)),
        "rls_in_use": d.get("rls_in_use").cloned().unwrap_or(json!(false)),
        "iso8208_supported": d.get("iso8208_supported").cloned().unwrap_or(json!(false)),
        "change_note": d.get("change_note").cloned().unwrap_or(json!(0)),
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
            h.insert("pos".into(), json!({ "lat": lat, "lon": lon }));
        }
    }
    if let Some(utc) = d.get("utc") {
        h.insert("time".into(), utc.clone());
    }
    if let Some(gs) = d.get("gs_id") {
        h.insert("gs".into(), json!({ "type": "Ground station", "id": gs }));
    }
    if let Some(c) = d.get("freq_search_cnt") {
        h.insert("freq_search_cnt".into(), c.clone());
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
                "who": { "dir": "downlink", "gs_id": 7, "gs_name": "Agana, Guam", "aircraft_id": 56, "icao": "A1B2C3" },
                "bps": 1800,
            })),
            ..Default::default()
        };
        let v = format_dumphfdl(&msg(MessageBody::Acars(core)), Some("XX-TEST-HFDL")).unwrap();
        let h = &v["hfdl"];
        assert_eq!(h["station"], "XX-TEST-HFDL");
        assert_eq!(h["freq"], 8_927_000);
        assert_eq!(h["bit_rate"], 1800);
        assert_eq!(h["slot"], "-");
        assert_eq!(h["sig_level"], -23.1);
        assert_eq!(h["noise_level"], -35.1, "rssi - snr");
        assert_eq!(h["freq_skew"], 0.0);
        assert_eq!(h["t"]["sec"], 1_795_348_800);
        let l = &h["lpdu"];
        assert_eq!(l["err"], false);
        assert_eq!(l["src"], json!({ "type": "Aircraft", "id": 56 }));
        assert_eq!(l["dst"]["type"], "Ground station");
        assert_eq!(l["dst"]["id"], 7);
        assert_eq!(l["ac_info"]["icao"], "A1B2C3");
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
