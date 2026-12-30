//! dumpvdl2 `decoded:json` output (FEED-2.1): re-encode an xng VDL2
//! ACARS-over-AVLC message into the nested `{vdl2:{…,avlc:{…,acars:{…}}}}`
//! object dumpvdl2 emits, so Airframes ingests it natively on UDP :5552.
//!
//! Field names + shapes are pinned to dumpvdl2 2.6.0 / libacars 2.2.1 output
//! captured on the vendored off-air fixture (see the golden in tests). The
//! AVLC link wrapper rides on the `#[serde(skip)]` transient `core.link`
//! field (stashed by `xng_mode_vdl2::to_message`), so it never leaks into the
//! public outputs and survives multi-block reassembly.
//!
//! Non-ACARS frames: XID frames (handoffs with the aircraft's location and
//! destination, link establishment, ground station information) are
//! emitted in dumpvdl2's `avlc.xid` shape. ATN frames carrying COTP keep
//! dumpvdl2's `x25.clnp.cotp` layering, and carry xng's own decode of the
//! session, ACSE and application (CPDLC, CM, ADS-C v2) under `cotp.atn`
//! (see `atn_layers`); link acknowledgements are not emitted.

use serde_json::{json, Map, Value};
use xng_types::{AcarsCore, Message, MessageBody};

/// dumpvdl2 address-type label for an xng `AddressType` (serde snake_case).
fn addr_type(kind: &str) -> &'static str {
    match kind {
        "aircraft" => "Aircraft",
        "ground_icao" | "ground_delegated" => "Ground station",
        "all_stations" => "All stations",
        _ => "Reserved",
    }
}

/// Render a VDL2 message as dumpvdl2 `decoded:json`, stamping `station` as
/// `vdl2.station` (the field the Airframes ingest reads as the station ident;
/// dumpvdl2 `--station-id`). ACARS over AVLC, XID frames and ATN frames
/// carrying COTP are emitted; `None` otherwise.
pub fn format_dumpvdl2(msg: &Message, station: Option<&str>) -> Option<Value> {
    if msg.mode != xng_types::Mode::Vdl2 {
        return None;
    }
    let core = match &msg.body {
        MessageBody::Acars(core) => core,
        MessageBody::Vdl2 { kind, details } if kind == "xid" => {
            let avlc = xid_avlc(details)?;
            return Some(envelope(msg, avlc, station));
        }
        // X.25 packets (most ATN traffic) are kind "avlc-i"; bare CLNP,
        // ES-IS and IDRP frames are kind "atn". Both carry the decode in
        // `details.atn`.
        MessageBody::Vdl2 { kind, details } if kind == "atn" || kind == "avlc-i" => {
            let avlc = atn_avlc(details)?;
            return Some(envelope(msg, avlc, station));
        }
        _ => return None,
    };
    let link = core.link.as_ref()?;
    let (src, dst, control) = (link.get("src")?, link.get("dst")?, link.get("control")?);

    // AVLC addresses. dumpvdl2 puts the A/G status (from the dst octet-1 bit)
    // on the transmitter (src); the C/R bit (src octet-5) gives Command/Response.
    let ag_on_ground = dst
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cr_response = src
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut src_obj = json!({
        "addr": src.get("addr"),
        "type": addr_type(src.get("kind").and_then(Value::as_str).unwrap_or("")),
        "status": if ag_on_ground { "On ground" } else { "Airborne" },
    });
    let _ = &mut src_obj;
    let dst_obj = json!({
        "addr": dst.get("addr"),
        "type": addr_type(dst.get("kind").and_then(Value::as_str).unwrap_or("")),
    });

    // Control field → frame type + sequence numbers.
    let ctype = control.get("type").and_then(Value::as_str).unwrap_or("");
    let poll = control
        .get("poll")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut avlc = json!({
        "src": src_obj,
        "dst": dst_obj,
        "cr": if cr_response { "Response" } else { "Command" },
        "poll": poll,
    });
    let a = avlc.as_object_mut().unwrap();
    match ctype {
        "info" => {
            a.insert("frame_type".into(), json!("I"));
            // dumpvdl2 2.6.0 prints an I-frame's N(S) as `rseq` and N(R) as
            // `sseq` (checked on off-air frames).
            a.insert(
                "rseq".into(),
                control.get("ns").cloned().unwrap_or(json!(0)),
            );
            a.insert(
                "sseq".into(),
                control.get("nr").cloned().unwrap_or(json!(0)),
            );
        }
        "supervisory" => {
            a.insert("frame_type".into(), json!("S"));
            a.insert(
                "rseq".into(),
                control.get("nr").cloned().unwrap_or(json!(0)),
            );
        }
        _ => {
            a.insert("frame_type".into(), json!("U"));
        }
    }

    let acars = libacars_object(msg, core);
    avlc.as_object_mut()
        .unwrap()
        .insert("acars".into(), Value::Object(acars));

    Some(envelope(msg, avlc, station))
}

/// The `{vdl2: {...}}` envelope around an `avlc` object.
fn envelope(msg: &Message, avlc: Value, station: Option<&str>) -> Value {
    // Envelope. app name/ver are hardcoded to the dumpvdl2 wire identity (not
    // xng's) so the ingest recognizes the producer. `sig_level`,
    // `noise_level` and `freq_skew` are always present: the Airframes
    // ingest's model requires all three and rejects the whole message when
    // one is missing. `burst_len_octets` and `idx` are required by the
    // acars_vdlm2_parser structs acars_router decodes into, so they are
    // always present too (`burst_len_octets` from the burst header,
    // `hdr_bits_fixed` from the header FEC).
    let ts = msg.timestamp;
    let link = match &msg.body {
        MessageBody::Acars(core) => core.link.as_ref(),
        MessageBody::Vdl2 { details, .. } => Some(details),
        _ => None,
    };
    let burst_len = link
        .and_then(|l| l.get("burst_len_octets"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let hdr_fixed = link
        .and_then(|l| l.get("hdr_bits_fixed"))
        .and_then(Value::as_u64);
    let (sig_level, noise_level, freq_skew) = signal_levels(msg);
    let mut vdl2 = json!({
        "app": { "name": "dumpvdl2", "ver": "2.6.0" },
        "t": { "sec": ts.timestamp(), "usec": ts.timestamp_subsec_micros() },
        "freq": msg.frequency_hz,
        "octets_corrected_by_fec": msg.decode.fec_corrected.unwrap_or(0),
        "sig_level": sig_level,
        "noise_level": noise_level,
        "freq_skew": freq_skew,
        "burst_len_octets": burst_len,
        "idx": msg.source.channel.as_ref().map_or(0, |c| c.index),
        "avlc": avlc,
    });
    if let Some(h) = hdr_fixed {
        vdl2["hdr_bits_fixed"] = json!(h);
    }
    if let Some(st) = station {
        vdl2["station"] = json!(st);
    }
    json!({ "vdl2": vdl2 })
}

/// dumpvdl2 XID names, indexed by C/R << 3 | P/F << 2 | h << 1 | r, where h
/// and r are the connection-management bits (both 1 when the parameter is
/// absent). ICAO Doc 9776 Table 5.12; dumpvdl2 `xid_names`.
const XID_NAMES: [(&str, &str); 16] = [
    ("", ""),
    ("XID_CMD_LCR", "Link Connection Refused"),
    ("XID_CMD_HO", "Handoff Request / Broadcast Handoff"),
    ("GSIF", "Ground Station Information Frame"),
    ("XID_CMD_LE", "Link Establishment"),
    ("", ""),
    ("XID_CMD_HO", "Handoff Initiation"),
    ("XID_CMD_LPM", "Link Parameter Modification"),
    ("", ""),
    ("", ""),
    ("", ""),
    ("", ""),
    ("XID_RSP_LE", "Link Establishment Response"),
    ("XID_RSP_LCR", "Link Connection Refused Response"),
    ("XID_RSP_HO", "Handoff Response"),
    ("XID_RSP_LPM", "Link Parameter Modification Response"),
];

/// dumpvdl2's JSON key for an xng XID parameter name.
fn xid_key(name: &str) -> String {
    match name {
        "parameter-set-id" => "param_set_id",
        "connection-management" => "conn_mgmt",
        "signal-quality" => "sqp",
        "autotune-frequency" => "autotune_freq",
        "destination-airport" => "dst_airport",
        "aircraft-location" => "ac_location",
        "ground-station-location" => "gs_location",
        "ground-station-address-filter" => "gs_addr_filter",
        "frequency-support-list" => "freq_support_list",
        other => return other.replace('-', "_"),
    }
    .to_string()
}

fn hex_octets(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

/// dumpvdl2 `modulations` bitfield names.
fn modulations(bits: u8) -> Value {
    let mut out = Vec::new();
    if bits & 2 != 0 {
        out.push("VDL-M2, D8PSK, 31500 bps");
    }
    if bits & 4 != 0 {
        out.push("VDL-M3, D8PSK, 31500 bps");
    }
    json!(out)
}

/// A 2-octet VDL2 frequency as dumpvdl2 prints it: `{freq_mhz,
/// modulation_support}` (dumpvdl2 `parse_freq`: 4 modulation bits, then the
/// frequency in 10 kHz steps above 100 MHz, rounded up to 25 kHz).
fn vdl2_frequency(b: &[u8]) -> Option<Value> {
    if b.len() < 2 {
        return None;
    }
    let freq = (u16::from_be_bytes([b[0], b[1]]) & 0x0fff) as u32;
    let mut khz = (freq + 10000) * 10;
    if !khz.is_multiple_of(25) {
        khz += 25 - khz % 25;
    }
    Some(json!({
        "freq_mhz": khz as f64 / 1000.0,
        "modulation_support": modulations(b[0] >> 4),
    }))
}

/// One XID parameter as dumpvdl2 prints it: `{name, value}`. The value's
/// shape follows the parameter (dumpvdl2 `xid.c` formatters); parameters
/// without a structured form are printed as their octets.
fn xid_param(p: &Value) -> Option<Value> {
    let name = p.get("name")?.as_str()?;
    let key = xid_key(name);
    let octets = hex_octets(p.get("value_hex").and_then(Value::as_str).unwrap_or(""));
    // dumpvdl2 `replace_nonprintable_chars`: anything outside 32..=126 is '.'.
    let ascii = || {
        json!(octets
            .iter()
            .map(|&b| if (32..=126).contains(&b) {
                b as char
            } else {
                '.'
            })
            .collect::<String>())
    };
    let value = match key.as_str() {
        "param_set_id" | "dst_airport" | "airport_coverage" | "nearest_airport_id" => ascii(),
        "ac_location" | "gs_location" => {
            let Some(loc) = p.get("location") else {
                return Some(json!({ "name": key, "value": octets }));
            };
            let ll = json!({ "lat": loc.get("lat"), "lon": loc.get("lon") });
            match loc.get("alt_ft") {
                Some(alt) if key == "ac_location" => json!({ "loc": ll, "alt": alt }),
                _ => ll,
            }
        }
        "autotune_freq" if octets.len() >= 2 => vdl2_frequency(&octets)?,
        "freq_support_list" => {
            // xng decoded each 6-octet entry's ground station address; the
            // frequency comes from the entry's first two octets.
            let entries = p
                .get("freq_support")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if entries.is_empty() || octets.len() != entries.len() * 6 {
                return Some(json!({ "name": key, "value": octets }));
            }
            json!(entries
                .iter()
                .zip(octets.chunks_exact(6))
                .map(|(e, c)| json!({ "gs_addr": e.get("gs_addr"), "gs_freq": vdl2_frequency(c) }))
                .collect::<Vec<_>>())
        }
        "xid_sequencing" if !octets.is_empty() => {
            json!({ "seq": octets[0] & 0x7, "retry": octets[0] >> 4 })
        }
        "conn_mgmt" if (1..=4).contains(&octets.len()) => {
            json!(octets.iter().fold(0u32, |v, &b| (v << 8) | b as u32))
        }
        "modulation_support" if octets.len() == 1 => modulations(octets[0]),
        "lcr_cause" if octets.len() >= 3 => {
            let mut c = json!({
                "cause_code": octets[0],
                "delay": u16::from_be_bytes([octets[1], octets[2]]),
            });
            if let Some(d) = lcr_cause_descr(octets[0]) {
                c["cause_descr"] = json!(d);
            }
            if octets.len() > 3 {
                c["additional_data"] = json!(octets[3..]);
            }
            c
        }
        "alternate_ground_stations"
        | "replacement_ground_stations"
        | "gs_addr_filter"
        | "system_mask" => match p.get("text").and_then(Value::as_str) {
            Some(text) => json!(text.split(',').collect::<Vec<_>>()),
            None => json!(octets),
        },
        _ => json!(octets),
    };
    Some(json!({ "name": key, "value": value }))
}

/// dumpvdl2 `lcr_causes`.
fn lcr_cause_descr(code: u8) -> Option<&'static str> {
    Some(match code {
        0x00 => "Bad local parameter",
        0x01 => "Out of link layer resources",
        0x02 => "Out of packet layer resources",
        0x03 => "Terrestrial network not available",
        0x04 => "Terrestrial network congestion",
        0x05 => "Cannot support autotune",
        0x06 => "Station cannot support initiating handoff",
        0x7f => "Other unspecified local reason",
        0x80 => "Bad global parameter",
        0x81 => "Protocol violation",
        0x82 => "Ground system out of resources",
        0xff => "Other unspecified system reason",
        _ => return None,
    })
}

/// The dumpvdl2 `avlc` object of an xng XID frame (`MessageBody::Vdl2`
/// details: `src`, `dst`, `control`, `params`).
fn xid_avlc(details: &Value) -> Option<Value> {
    let src = details.get("src")?;
    let dst = details.get("dst")?;
    let control = details.get("control")?;
    let params = details.get("params")?.as_array()?;
    let kind = |e: &Value| addr_type(e.get("kind").and_then(Value::as_str).unwrap_or(""));
    let ag_on_ground = dst
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cr_response = src
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let poll = control
        .get("poll")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut pub_params = Vec::new();
    let mut vdl_params = Vec::new();
    let mut conn_mgmt: Option<u8> = None;
    for p in params {
        let Some(param) = xid_param(p) else { continue };
        if param["name"] == "conn_mgmt" {
            conn_mgmt = param["value"].as_u64().map(|v| v as u8);
        }
        match p.get("group").and_then(Value::as_u64) {
            Some(0x80) => pub_params.push(param),
            Some(0xF0) => vdl_params.push(param),
            _ => {}
        }
    }
    if vdl_params.is_empty() {
        return None; // dumpvdl2: vdl_params are mandatory
    }
    let (h, r) = conn_mgmt.map(|c| (c & 1, (c >> 1) & 1)).unwrap_or((1, 1));
    let idx =
        ((cr_response as usize) << 3) | ((poll as usize) << 2) | ((h as usize) << 1) | r as usize;
    let (type_name, type_descr) = XID_NAMES[idx];
    let mut xid = json!({ "err": false, "vdl_params": vdl_params });
    if !pub_params.is_empty() {
        xid["pub_params"] = json!(pub_params);
    }
    if !type_name.is_empty() {
        xid["type"] = json!(type_name);
        xid["type_descr"] = json!(type_descr);
    }
    Some(json!({
        "src": {
            "addr": src.get("addr"),
            "type": kind(src),
            "status": if ag_on_ground { "On ground" } else { "Airborne" },
        },
        "dst": { "addr": dst.get("addr"), "type": kind(dst) },
        "cr": if cr_response { "Response" } else { "Command" },
        "frame_type": "U",
        "cmd": "XID",
        "pf": poll,
        "xid": xid,
    }))
}

/// `(sig_level, noise_level, freq_skew)` for the dumpvdl2/dumphfdl
/// envelopes, rounded to 0.1. The noise floor falls back to signal minus SNR
/// when only those were measured; a value that was never measured is 0.
pub(crate) fn signal_levels(msg: &Message) -> (f64, f64, f64) {
    let r = |v: f32| (v as f64 * 10.0).round() / 10.0;
    let s = &msg.signal;
    let sig = s.rssi_db.map(r).unwrap_or(0.0);
    let noise = s
        .noise_db
        .or_else(|| Some(s.rssi_db? - s.snr_db?))
        .map(r)
        .unwrap_or(0.0);
    (sig, noise, s.freq_skew_hz.map(r).unwrap_or(0.0))
}

/// The libacars `acars` object both dumpvdl2 and dumphfdl `decoded:json`
/// nest under their link layer: `{err, crc_ok, more, reg, mode, label,
/// blk_id, ack, flight, msg_num, msg_num_seq, msg_text}`.
pub(crate) fn libacars_object(msg: &Message, core: &AcarsCore) -> serde_json::Map<String, Value> {
    let reg = core.tail.as_deref().map(|t| {
        // ACARS registration is a 7-char dot-left-padded field; xng strips the
        // leading fill, so reconstruct it (".HB-IJW").
        let mut s = t.to_string();
        while s.len() < 7 {
            s.insert(0, '.');
        }
        s
    });
    // xng's combined 4-char msg number ("M06A") splits into the 3-char id +
    // the sequence char dumpvdl2 reports separately. Split on CHAR boundaries
    // (not byte offsets) so a garbled non-ASCII msg_num can never land mid-
    // codepoint and silently drop the whole field — ACARS msg nums are ASCII,
    // but the feed serializer must stay total on any input.
    let (msg_num, msg_num_seq) = match core.msg_num.as_deref() {
        Some(m) if m.chars().count() >= 4 => (
            Some(m.chars().take(3).collect::<String>()),
            Some(m.chars().skip(3).take(1).collect::<String>()),
        ),
        other => (other.map(str::to_string), None),
    };
    let mut acars = serde_json::Map::new();
    let errored = !msg.decode.crc_ok || msg.decode.errors.unwrap_or(0) > 0;
    acars.insert("err".into(), json!(errored));
    acars.insert("crc_ok".into(), json!(msg.decode.crc_ok));
    acars.insert("more".into(), json!(core.more_to_come));
    if let Some(r) = reg {
        acars.insert("reg".into(), json!(r));
    }
    acars.insert("mode".into(), json!(core.mode.to_string()));
    acars.insert("label".into(), json!(core.label));
    if let Some(b) = core.block_id {
        acars.insert("blk_id".into(), json!(b.to_string()));
    }
    // dumpvdl2 emits the ack char, or the literal "!" for a NAK.
    acars.insert(
        "ack".into(),
        json!(core
            .ack
            .map(|c| c.to_string())
            .unwrap_or_else(|| "!".into())),
    );
    if let Some(f) = &core.flight {
        acars.insert("flight".into(), json!(f));
    }
    if let Some(m) = msg_num {
        acars.insert("msg_num".into(), json!(m));
    }
    if let Some(s) = msg_num_seq {
        acars.insert("msg_num_seq".into(), json!(s));
    }
    // libacars always prints msg_text, empty for label _d acknowledgements.
    acars.insert("msg_text".into(), json!(core.text));
    acars.insert("reassembly".into(), json!(reassembly_status(core)));
    if let Some((key, value)) = core.app.as_ref().and_then(acars_application) {
        acars.insert(key.into(), value);
    }
    acars
}

/// Multi-block reassembly state of an ACARS message: `complete` when xng
/// joined several blocks, `skipped` for a single-block message, else the
/// reassembler's own status (`in progress`, `duplicate`, ...).
fn reassembly_status(core: &AcarsCore) -> String {
    if core.reassembled {
        return "complete".into();
    }
    match core.assstat.as_deref() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "skipped".into(),
    }
}

/// The ACARS applications Airframes recognizes, from xng's decode
/// (`AcarsCore::app`): ARINC 622 envelopes (`arinc622` with the ground
/// address, the IMI and xng's ADS-C or CPDLC decode), media advisories
/// (`media-adv`), MIAM and OHMA. Other xng decodes stay out of the feed:
/// Airframes decodes the text itself.
fn acars_application(app: &Value) -> Option<(&'static str, Value)> {
    let kind = app.get("app")?.as_str()?;
    let mut body = app.as_object()?.clone();
    body.remove("app");
    match kind {
        "adsc" | "cpdlc" => {
            let mut env = Map::new();
            for (from, to) in [
                ("imi", "msg_type"),
                ("crc_ok", "crc_ok"),
                ("gs_addr", "gs_addr"),
                ("air_reg", "air_addr"),
            ] {
                if let Some(v) = body.remove(from) {
                    let v = match (from, v) {
                        ("imi", Value::String(s)) => json!(s.to_uppercase()),
                        (_, v) => v,
                    };
                    env.insert(to.into(), v);
                }
            }
            env.insert(kind.into(), Value::Object(body));
            Some(("arinc622", Value::Object(env)))
        }
        "media_advisory" => Some(("media-adv", media_advisory(body))),
        "miam" => {
            // xng's decode of the message inside stays out, like other decodes.
            body.remove("inner");
            Some(("miam", Value::Object(body)))
        }
        "ohma" => Some(("ohma", body.remove("message").unwrap_or(Value::Null))),
        _ => None,
    }
}

/// A media advisory in libacars' layout (`current_link` with its code, name,
/// state and time; `links_avail` as code and name pairs), which is what
/// dumpvdl2 and dumphfdl nest under `media-adv`. xng's own layout is kept
/// when a field libacars needs is missing.
fn media_advisory(body: Map<String, Value>) -> Value {
    let reshaped = || -> Option<Value> {
        let mut t = body.get("time")?.as_str()?.split(':').map(str::parse::<u8>);
        let (hour, min, sec) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
        let codes = body.get("available")?.as_array()?;
        let names = body.get("available_names")?.as_array()?;
        let links: Vec<Value> = codes
            .iter()
            .zip(names)
            .map(|(code, descr)| json!({ "code": code, "descr": descr }))
            .collect();
        let mut out = json!({
            "err": false,
            "version": body.get("version").cloned().unwrap_or(json!(0)),
            "current_link": {
                "code": body.get("current_link")?,
                "descr": body.get("current_link_name")?,
                "established": body.get("established")?,
                "time": { "hour": hour, "min": min, "sec": sec },
            },
            "links_avail": links,
        });
        // Free text after the links (libacars `text`).
        if let Some(text) = body.get("text").filter(|t| !t.is_null()) {
            out["text"] = text.clone();
        }
        Some(out)
    };
    reshaped().unwrap_or(Value::Object(body))
}

/// An ATN I-frame in dumpvdl2's layering (`x25.clnp.cotp`), with xng's
/// decode of the upper layers under `cotp.atn`. `None` for ATN frames
/// without COTP (link management, IDRP, ES-IS, X.25 call setup).
///
/// The X.25, CLNP and COTP fields use dumpvdl2's names so Airframes reads
/// them like dumpvdl2's frames; CLNP options (`clnp.options`) and COTP
/// variable-part parameters (`pdu_list[].params`) are xng's own decode.
fn atn_avlc(details: &Value) -> Option<Value> {
    let atn = details.get("atn")?;
    if atn.get("layer").and_then(Value::as_str) != Some("x25")
        || atn.get("kind")?.as_str()? != "data"
    {
        return None;
    }
    let net = atn.get("network")?;
    let cotp = net.get("cotp")?;
    let src = details.get("src")?;
    let dst = details.get("dst")?;
    let control = details.get("control")?;

    let mut cotp_out = json!({ "pdu_list": tpdu_list(cotp) });
    let atn_out = atn_layers(cotp);
    if !atn_out.is_empty() {
        cotp_out["atn"] = Value::Object(atn_out);
    }

    let mut clnp = json!({ "err": false });
    let compressed = net
        .get("compressed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    clnp["compressed"] = json!(compressed);
    if compressed {
        for k in [
            "local_ref_a",
            "priority",
            "lifetime",
            "flags",
            "pdu_id",
            "offset",
            "pdu_total_len",
            "more",
        ] {
            if let Some(v) = net.get(k) {
                clnp[k] = v.clone();
            }
        }
        if net.get("reassembled").is_some() {
            clnp["reasm_status"] = json!("complete");
        }
    } else {
        let nsap = |k: &str| json!(hex_octets(net.get(k).and_then(Value::as_str).unwrap_or("")));
        let pdu_type = net.get("pdu_type").and_then(Value::as_u64).unwrap_or(0x1C);
        clnp["pdu_type"] = json!(pdu_type);
        clnp["pdu_type_name"] = json!(match pdu_type {
            0x1C => "Data",
            0x1D => "Multicast Data",
            0x1E => "Echo Request",
            0x1F => "Echo Reply",
            0x01 => "Error Report",
            _ => "unknown",
        });
        clnp["src_nsap"] = nsap("src_nsap");
        clnp["dst_nsap"] = nsap("dst_nsap");
        let lifetime = net
            .get("lifetime_500ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        clnp["lifetime"] = json!(lifetime / 2.0);
        let flag = |k: &str| net.get(k).and_then(Value::as_bool).unwrap_or(false);
        let sp = flag("sp");
        clnp["flags"] = json!({ "SP": sp, "MS": flag("ms"), "ER": flag("er") });
        if sp {
            clnp["segmentation"] = json!({
                "pdu_id": net.get("pdu_id"),
                "segment_offset": net.get("segment_offset"),
                "pdu_total_len": net.get("total_len"),
            });
        }
        clnp["reasm_status"] = json!(if net.get("reassembled").is_some() {
            "complete"
        } else if sp {
            "skipped"
        } else {
            "unknown"
        });
    }
    if let Some(opts) = net.get("options") {
        clnp["options"] = opts.clone();
    }
    clnp["cotp"] = cotp_out;

    let lcn = atn.get("lcn").and_then(Value::as_u64).unwrap_or(0);
    let more = atn.get("more").and_then(Value::as_bool).unwrap_or(false);
    let x25 = json!({
        "err": false,
        "pkt_type": 0,
        "pkt_type_name": "Data",
        "chan_group": lcn >> 8,
        "chan_num": lcn & 0xFF,
        "sseq": atn.get("ps").cloned().unwrap_or(json!(0)),
        "rseq": atn.get("pr").cloned().unwrap_or(json!(0)),
        "more": more,
        "reasm_status": if atn.get("x25_reassembled").is_some() { "complete" } else { "skipped" },
        "clnp": clnp,
    });

    let ag_on_ground = dst
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cr_response = src
        .get("status_bit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kind = |e: &Value| addr_type(e.get("kind").and_then(Value::as_str).unwrap_or(""));
    Some(json!({
        "src": {
            "addr": src.get("addr"),
            "type": kind(src),
            "status": if ag_on_ground { "On ground" } else { "Airborne" },
        },
        "dst": { "addr": dst.get("addr"), "type": kind(dst) },
        "cr": if cr_response { "Response" } else { "Command" },
        "frame_type": "I",
        // dumpvdl2 2.6.0 prints an I-frame's N(S) as `rseq` and N(R) as
        // `sseq`; the feed keeps its field values.
        "rseq": control.get("ns").cloned().unwrap_or(json!(0)),
        "sseq": control.get("nr").cloned().unwrap_or(json!(0)),
        "poll": control.get("poll").and_then(Value::as_bool).unwrap_or(false),
        "x25": x25,
    }))
}

/// xng's decode of what the transport carries: the session protocol
/// (`session`), presentation context, ACSE (`acse` summary and the full
/// `acse_asn1` value), the application summary (`app`: CPDLC message
/// elements with their text, CM logon flight and airports, ADS-C position
/// and contract) and its full ASN.1 value (`app_asn1`), named after the
/// ICAO ASN.1 definitions. User data that does not decode is kept as hex
/// (`app_undecoded`, `user_data_hex`).
fn atn_layers(cotp: &Value) -> Map<String, Value> {
    const KEYS: [&str; 10] = [
        "session",
        "presentation_context",
        "acse",
        "acse_asn1",
        "acse_undecoded_len",
        "app",
        "app_asn1",
        "app_undecoded_len",
        "app_undecoded",
        "user_data_hex",
    ];
    KEYS.iter()
        .filter_map(|&k| cotp.get(k).map(|v| (k.to_string(), v.clone())))
        .collect()
}

/// The COTP TPDUs of a network data unit, in order, as dumpvdl2 lists them.
fn tpdu_list(cotp: &Value) -> Vec<Value> {
    let summary = |t: &Value| {
        let name = t.get("tpdu").and_then(Value::as_str).unwrap_or("");
        let (code, descr) = match name {
            "CR" => (0xE0, "Connect Request"),
            "CC" => (0xD0, "Connect Confirm"),
            "DR" => (0x80, "Disconnect Request"),
            "DC" => (0xC0, "Disconnect Confirm"),
            "DT" => (0xF0, "Data"),
            "ED" => (0x10, "Expedited Data"),
            "AK" => (0x60, "Data Ack"),
            "EA" => (0x20, "Expedited Data Ack"),
            "RJ" => (0x50, "Reject"),
            _ => (0x70, "Error"),
        };
        let get = |k: &str| t.get(k).cloned();
        let int = |k: &str| {
            t.get(k)
                .and_then(|v| v.as_i64().or_else(|| v.as_bool().map(i64::from)))
        };
        let mut v = json!({
            "err": false,
            "tpdu_code": code,
            "tpdu_code_descr": descr,
            "extended": t.get("extended").and_then(Value::as_bool).unwrap_or(false),
        });
        if matches!(name, "CR" | "CC" | "DR" | "DC") {
            v["src_ref"] = get("src_ref").unwrap_or(json!(0));
        }
        v["dst_ref"] = get("dst_ref").unwrap_or(json!(0));
        match name {
            "CR" | "CC" => {
                v["credit"] = get("credit").unwrap_or(json!(0));
                let class = int("class").unwrap_or(0);
                let options = int("options").unwrap_or(0);
                v["proto_class"] = json!(class);
                v["options"] = json!(options);
                v["use_extended_pdu_formats"] = json!(options & 2 != 0);
            }
            "AK" | "RJ" => {
                v["credit"] = get("credit").unwrap_or(json!(0));
                v["rseq"] = get("tpdu_seq").unwrap_or(json!(0));
            }
            "EA" => v["rseq"] = get("tpdu_seq").unwrap_or(json!(0)),
            "DT" | "ED" => {
                v["sseq"] = get("tpdu_seq").unwrap_or(json!(0));
                v["req_of_ack"] = json!(int("roa").unwrap_or(0));
                v["eot"] = json!(int("eot").unwrap_or(0));
                v["reasm_status"] = json!(t
                    .get("reasm_status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"));
            }
            "DR" => {
                if let Some(r) = int("reason") {
                    v["disc_reason_code"] = json!(r);
                    if let Some(text) = t.get("reason_text") {
                        v["disc_reason"] = text.clone();
                    }
                }
            }
            _ => {}
        }
        if let Some(params) = t.get("params") {
            v["params"] = params.clone();
        }
        v
    };
    let mut out: Vec<Value> = cotp
        .get("concatenated")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(summary).collect())
        .unwrap_or_default();
    out.push(summary(cotp));
    out
}
