//! HFDL messages as dumphfdl's `decoded:text` output: a header line with the
//! time, frequency and signal figures, then the PDU laid out one field per
//! line, then an empty line.
//!
//! The text is rendered from the same object the JSON output sends
//! (`outputs::dumphfdl_json`), so the two always agree. The layout follows
//! dumphfdl 1.7.0 and libacars for the HFDL layers, the ACARS header and
//! text, and media advisories; it was compared line by line with dumphfdl on
//! the same recordings (docs/notes/HFDL.md). What libacars decodes further
//! inside an ACARS message (ADS-C, CPDLC, MIAM) is listed field by field
//! under its name, not in libacars's wording.

use serde_json::Value;
use xng_types::{Message, MessageBody};

use crate::outputs::dumphfdl_json::format_dumphfdl;

/// How the header's time is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextOptions {
    /// UTC instead of local time (dumphfdl `--utc`).
    pub utc: bool,
    /// With milliseconds (dumphfdl `--milliseconds`).
    pub milliseconds: bool,
}

/// One message as text, ending in an empty line. `None` for what
/// [`format_dumphfdl`] does not send.
pub fn format_text(msg: &Message, opts: TextOptions) -> Option<String> {
    let v = format_dumphfdl(msg, None)?;
    let h = v.get("hfdl")?;
    let details = match &msg.body {
        MessageBody::Acars(core) => core.link.as_ref(),
        MessageBody::Hfdl { details, .. } => Some(details),
        _ => None,
    };
    let raw = details
        .and_then(|d| d.get("raw_hex"))
        .and_then(Value::as_str)
        .and_then(unhex);

    let mut out = String::new();
    let f = |k: &str| h.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let (sig, noise) = (f("sig_level"), f("noise_level"));
    out.push_str(&format!(
        "[{}] [{:.1} kHz] [{:.1} Hz] [{:.1}/{:.1} dBFS] [{:.1} dB] [{} bps] [{}]\n",
        timestamp(msg.timestamp, opts),
        (f("freq") / 1000.0) as f32,
        f("freq_skew"),
        sig,
        noise,
        sig - noise,
        h.get("bit_rate").and_then(Value::as_u64).unwrap_or(0),
        h.get("slot").and_then(Value::as_str).unwrap_or("-"),
    ));
    if let Some(raw) = &raw {
        hexdump(&mut out, raw, 1);
    }
    if let Some(s) = h.get("spdu") {
        spdu(&mut out, s);
    } else if let Some(m) = h.get("mpdu") {
        mpdu(&mut out, m);
    } else if let Some(l) = h.get("lpdu") {
        let crc_failed = details
            .and_then(|d| d.get("crc_ok"))
            .and_then(Value::as_bool)
            == Some(false);
        lpdu(&mut out, l, crc_failed, msg);
    }
    out.push('\n');
    Some(out)
}

fn timestamp(t: chrono::DateTime<chrono::Utc>, opts: TextOptions) -> String {
    let mut t = t;
    let mut millis = 0;
    if opts.milliseconds {
        // Rounded, carrying into the second, as dumphfdl does.
        millis = (t.timestamp_subsec_micros() as f64 / 1000.0).round() as i64;
        if millis > 999 {
            millis -= 1000;
            t += chrono::Duration::seconds(1);
        }
    }
    let ms = if opts.milliseconds {
        format!(".{millis:03}")
    } else {
        String::new()
    };
    if opts.utc {
        // The C library names UTC "GMT" here.
        format!("{}{ms} GMT", t.format("%F %T"))
    } else {
        let l = t.with_timezone(&chrono::Local);
        format!("{}{ms} {}", l.format("%F %T"), l.format("%Z"))
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn line(out: &mut String, indent: usize, text: &str) {
    for _ in 0..indent {
        out.push(' ');
    }
    out.push_str(text);
    out.push('\n');
}

/// 16 octets a row in two groups of 8, then the printable characters.
fn hexdump(out: &mut String, data: &[u8], indent: usize) {
    for row in data.chunks(16) {
        let mut l = String::new();
        for j in 0..16 {
            match row.get(j) {
                Some(b) => l.push_str(&format!("{b:02x} ")),
                None => l.push_str("   "),
            }
            if j == 7 {
                l.push(' ');
            }
        }
        l.push_str(" |");
        for j in 0..16 {
            match row.get(j) {
                Some(&b) if (32..=126).contains(&b) => l.push(b as char),
                Some(_) => l.push('.'),
                None => l.push(' '),
            }
            if j == 7 {
                l.push(' ');
            }
        }
        l.push('|');
        line(out, indent, &l);
    }
}

/// A ground station by name, or by number when the system table has none.
fn gs(v: &Value) -> String {
    match v.get("name").and_then(Value::as_str) {
        Some(n) => n.to_string(),
        None => v.get("id").and_then(Value::as_u64).unwrap_or(0).to_string(),
    }
}

/// An aircraft by its ID on the channel, with the ICAO address when a logon
/// was heard.
fn ac(v: &Value) -> String {
    let id = v
        .get("id")
        .and_then(Value::as_u64)
        .map(|i| i.to_string())
        .unwrap_or_else(|| "?".into());
    match v
        .get("ac_info")
        .and_then(|a| a.get("icao"))
        .and_then(Value::as_str)
    {
        Some(icao) => format!("{id} ({icao})"),
        None => id,
    }
}

/// A frequency list: kHz with one decimal, or the bare frequency ID.
fn freqs(v: Option<&Value>) -> String {
    let one = |f: &Value| match f.get("freq").and_then(Value::as_f64) {
        Some(khz) => format!("{khz:.1}"),
        None => f.get("id").and_then(Value::as_u64).unwrap_or(0).to_string(),
    };
    v.and_then(Value::as_array)
        .map(|l| l.iter().map(one).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

fn int(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn flag(v: &Value, k: &str) -> u8 {
    u8::from(v.get(k).and_then(Value::as_bool).unwrap_or(false))
}

fn is_err(v: &Value) -> bool {
    v.get("err").and_then(Value::as_bool) == Some(true)
}

fn spdu(out: &mut String, s: &Value) {
    if is_err(s) {
        // "PDU": with a failed check it is not even sure which kind it is.
        return line(out, 0, "-- Unparseable PDU (CRC check failed)");
    }
    line(out, 0, "Uplink SPDU:");
    line(
        out,
        1,
        &format!("Src GS: {}", s.get("src").map(gs).unwrap_or_default()),
    );
    line(
        out,
        1,
        &format!(
            "Squitter: ver: {} rls: {} iso: {}",
            int(s, "spdu_version"),
            flag(s, "rls"),
            flag(s, "iso")
        ),
    );
    line(
        out,
        2,
        &format!(
            "Change note: {}",
            s.get("change_note")
                .and_then(Value::as_str)
                .unwrap_or("None")
        ),
    );
    line(
        out,
        2,
        &format!(
            "TDMA Frame: index: {} offset: {}",
            int(s, "frame_index"),
            int(s, "frame_offset")
        ),
    );
    line(
        out,
        2,
        &format!("Minimum priority: {}", int(s, "min_priority")),
    );
    line(
        out,
        2,
        &format!("System table version: {}", int(s, "systable_version")),
    );
    line(out, 2, "Ground station status:");
    for g in s
        .get("gs_status")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        line(
            out,
            2,
            &format!("ID: {}", g.get("gs").map(gs).unwrap_or_default()),
        );
        line(out, 3, &format!("UTC sync: {}", flag(g, "utc_sync")));
        line(
            out,
            3,
            &format!("Frequencies in use: {}", freqs(g.get("freqs"))),
        );
    }
}

fn mpdu(out: &mut String, m: &Value) {
    if is_err(m) {
        return line(out, 0, "-- Unparseable PDU (CRC check failed)");
    }
    match m.get("dsts").and_then(Value::as_array) {
        Some(dsts) => {
            line(out, 0, "Uplink MPDU:");
            line(
                out,
                1,
                &format!("Src GS: {}", m.get("src").map(gs).unwrap_or_default()),
            );
            for d in dsts {
                line(
                    out,
                    1,
                    &format!("Dst AC: {}", d.get("dst").map(ac).unwrap_or_default()),
                );
                line(out, 2, &format!("LPDU count: {}", int(d, "lpdu_cnt")));
            }
        }
        None => {
            line(out, 0, "Downlink MPDU:");
            line(
                out,
                1,
                &format!("Src AC: {}", m.get("src").map(ac).unwrap_or_default()),
            );
            line(
                out,
                1,
                &format!("Dst GS: {}", m.get("dst").map(gs).unwrap_or_default()),
            );
        }
    }
}

fn lpdu(out: &mut String, l: &Value, crc_failed: bool, msg: &Message) {
    if is_err(l) {
        let why = if crc_failed {
            " (CRC check failed)"
        } else {
            ""
        };
        return line(out, 0, &format!("-- Unparseable LPDU{why}"));
    }
    let uplink = l
        .get("src")
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        == Some("Ground station");
    if uplink {
        line(out, 0, "Uplink LPDU:");
        line(
            out,
            1,
            &format!("Src GS: {}", l.get("src").map(gs).unwrap_or_default()),
        );
        line(
            out,
            1,
            &format!("Dst AC: {}", l.get("dst").map(ac).unwrap_or_default()),
        );
    } else {
        line(out, 0, "Downlink LPDU:");
        line(
            out,
            1,
            &format!("Src AC: {}", l.get("src").map(ac).unwrap_or_default()),
        );
        line(
            out,
            1,
            &format!("Dst GS: {}", l.get("dst").map(gs).unwrap_or_default()),
        );
    }
    let type_id = l.get("type").map(|t| int(t, "id")).unwrap_or(0);
    let known = u8::try_from(type_id)
        .ok()
        .and_then(xng_mode_hfdl::pdu::lpdu_type_name);
    match known {
        Some(name) => line(out, 1, &format!("Type: {name}")),
        None => line(out, 1, &format!("Type: unknown (0x{type_id:02x})")),
    }
    if let Some(icao) = l
        .get("ac_info")
        .and_then(|a| a.get("icao"))
        .and_then(Value::as_str)
    {
        line(out, 2, &format!("ICAO: {icao}"));
    }
    if let Some(r) = l.get("reason") {
        line(
            out,
            2,
            &format!(
                "Reason: {} ({})",
                int(r, "code"),
                r.get("descr").and_then(Value::as_str).unwrap_or("Reserved")
            ),
        );
    }
    if let Some(id) = l.get("assigned_ac_id").and_then(Value::as_u64) {
        line(out, 2, &format!("Assigned AC ID: {id}"));
    }
    match l.get("hfnpdu") {
        Some(h) => hfnpdu(out, h),
        // An LPDU type with no layout of its own: its octets (without the
        // checksum), as dumphfdl shows what it cannot read.
        None if known.is_none() => {
            if let Some(raw) = msg.raw.as_deref().filter(|r| r.len() > 2) {
                let body = &raw[..raw.len() - 2];
                line(out, 1, &format!("Data ({} bytes):", body.len()));
                hexdump(out, body, 2);
            }
        }
        None => {}
    }
}

fn time_of(v: Option<&Value>) -> String {
    let v = v.cloned().unwrap_or(Value::Null);
    format!(
        "{:02}:{:02}:{:02}",
        int(&v, "hour"),
        int(&v, "min"),
        int(&v, "sec")
    )
}

/// A coordinate as dumphfdl prints its single-precision value.
fn coord(pos: Option<&Value>, k: &str) -> String {
    let v = pos
        .and_then(|p| p.get(k))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    format!("{:.7}", v as f32)
}

fn hfnpdu(out: &mut String, h: &Value) {
    if is_err(h) {
        return line(out, 1, "-- Unparseable HFNPDU");
    }
    let t = h.get("type").cloned().unwrap_or(Value::Null);
    let id = int(&t, "id");
    match t
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| *n != "unknown")
    {
        Some(name) => line(out, 1, &format!("{name}:")),
        None => line(out, 1, &format!("Unknown HFNPDU type (0x{id:02x}):")),
    }
    match id {
        208 => {
            line(out, 2, &format!("Version: {}", int(h, "version")));
            let p = h.get("systable_partial").cloned().unwrap_or(Value::Null);
            line(
                out,
                2,
                &format!("Part: {} of {}", int(&p, "part_num"), int(&p, "parts_cnt")),
            );
        }
        209 => {
            line(out, 2, &format!("Version: {}", int(h, "version")));
            line(
                out,
                2,
                &format!(
                    "Flight ID: {}",
                    h.get("flight_id").and_then(Value::as_str).unwrap_or("")
                ),
            );
            line(out, 2, &format!("Lat: {}", coord(h.get("pos"), "lat")));
            line(out, 2, &format!("Lon: {}", coord(h.get("pos"), "lon")));
            line(out, 2, &format!("Time: {}", time_of(h.get("time"))));
            line(out, 2, &format!("Flight leg: {}", int(h, "flight_leg_num")));
            line(
                out,
                2,
                &format!("GS ID: {}", h.get("gs").map(gs).unwrap_or_default()),
            );
            let fr = h.get("frequency").cloned().unwrap_or(Value::Null);
            let f = match fr.get("freq").and_then(Value::as_f64) {
                Some(khz) => format!("{khz:.1}"),
                // `id` is the one-bit mask dumphfdl writes: back to the index.
                None => int(&fr, "id").trailing_zeros().to_string(),
            };
            line(out, 2, &format!("Frequency: {f}"));
            let pair = |k: &str, a: &str, b: &str| {
                let v = h.get(k).cloned().unwrap_or(Value::Null);
                (int(&v, a), int(&v, b))
            };
            let (cur, prev) = pair("freq_search_cnt", "cur_leg", "prev_leg");
            line(out, 2, "Frequency search count:");
            line(out, 3, &format!("This leg: {cur}"));
            line(out, 3, &format!("Prev leg: {prev}"));
            let (cur, prev) = pair("hfdl_disabled_duration", "this_leg", "prev_leg");
            line(out, 2, "HFDL disabled duration:");
            line(out, 3, &format!("This leg: {cur} sec"));
            line(out, 3, &format!("Prev leg: {prev} sec"));
            let stats = h.get("pdu_stats").cloned().unwrap_or(Value::Null);
            for (key, label) in [
                ("mpdus_rx_ok_cnt", "MPDUs received             "),
                ("mpdus_rx_err_cnt", "MPDUs received with errors "),
                ("mpdus_tx_cnt", "MPDUs transmitted          "),
                ("mpdus_delivered_cnt", "MPDUs delivered            "),
            ] {
                let s = stats.get(key).cloned().unwrap_or(Value::Null);
                line(
                    out,
                    2,
                    &format!(
                        "{label}: 300 bps: {:3}   600 bps: {:3}   1200 bps: {:3}   1800 bps: {:3}",
                        int(&s, "300bps"),
                        int(&s, "600bps"),
                        int(&s, "1200bps"),
                        int(&s, "1800bps")
                    ),
                );
            }
            line(
                out,
                2,
                &format!("SPDUs received: {}", int(&stats, "spdus_rx_ok_cnt")),
            );
            line(
                out,
                2,
                &format!("SPDUs missed: {}", int(&stats, "spdus_missed_cnt")),
            );
            let c = h
                .get("last_freq_change_cause")
                .cloned()
                .unwrap_or(Value::Null);
            line(
                out,
                2,
                &format!(
                    "Last frequency change cause: {} ({})",
                    int(&c, "code"),
                    c.get("descr").and_then(Value::as_str).unwrap_or("unknown")
                ),
            );
        }
        210 => line(
            out,
            2,
            &format!("Request data: 0x{:x}", int(h, "request_data")),
        ),
        213 => {
            line(
                out,
                2,
                &format!(
                    "Flight ID: {}",
                    h.get("flight_id").and_then(Value::as_str).unwrap_or("")
                ),
            );
            line(out, 2, &format!("Lat: {}", coord(h.get("pos"), "lat")));
            line(out, 2, &format!("Lon: {}", coord(h.get("pos"), "lon")));
            line(out, 2, &format!("Time: {}", time_of(h.get("utc_time"))));
            for g in h
                .get("freq_data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                line(
                    out,
                    2,
                    &format!("GS ID: {}", g.get("gs").map(gs).unwrap_or_default()),
                );
                line(
                    out,
                    4,
                    &format!("Listening on: {}", freqs(g.get("listening_on_freqs"))),
                );
                line(
                    out,
                    4,
                    &format!("Heard on: {}", freqs(g.get("heard_on_freqs"))),
                );
            }
        }
        _ => {}
    }
    if let Some(a) = h.get("acars") {
        acars(out, a, 2);
    }
}

fn text_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// libacars's ACARS layout.
fn acars(out: &mut String, a: &Value, indent: usize) {
    if is_err(a) {
        return line(out, indent, "-- Unparseable ACARS message");
    }
    let crc_ok = a.get("crc_ok").and_then(Value::as_bool).unwrap_or(true);
    line(
        out,
        indent,
        if crc_ok {
            "ACARS:"
        } else {
            "ACARS (warning: CRC error):"
        },
    );
    let i = indent + 1;
    line(out, i, &format!("Reassembly: {}", text_of(a, "reassembly")));
    // Only a downlink block carries a flight and a message number.
    let downlink = a.get("flight").is_some();
    let mut l = format!("Reg: {}", text_of(a, "reg"));
    if downlink {
        l.push_str(&format!(" Flight: {}", text_of(a, "flight")));
    }
    line(out, i, &l);
    let mut l = format!(
        "Mode: {} Label: {} Blk id: {} More: {} Ack: {}",
        text_of(a, "mode"),
        text_of(a, "label"),
        text_of(a, "blk_id"),
        flag(a, "more"),
        text_of(a, "ack"),
    );
    if downlink {
        l.push_str(&format!(
            " Msg num: {}{}",
            text_of(a, "msg_num"),
            text_of(a, "msg_num_seq")
        ));
    }
    line(out, i, &l);
    let sublabel = text_of(a, "sublabel");
    if !sublabel.is_empty() {
        let mut l = format!("Sublabel: {sublabel}");
        let mfi = text_of(a, "mfi");
        if !mfi.is_empty() {
            l.push_str(&format!(" MFI: {mfi}"));
        }
        line(out, i, &l);
    }
    let text = text_of(a, "msg_text");
    if !text.is_empty() {
        line(out, i, "Message:");
        for t in text.split('\n') {
            line(out, i + 1, t.trim_end_matches('\r'));
        }
    }
    // What was decoded inside the message.
    const HEADER: &[&str] = &[
        "err",
        "crc_ok",
        "more",
        "reassembly",
        "reg",
        "mode",
        "label",
        "blk_id",
        "ack",
        "flight",
        "msg_num",
        "msg_num_seq",
        "sublabel",
        "mfi",
        "msg_text",
    ];
    for (k, v) in a.as_object().into_iter().flatten() {
        if HEADER.contains(&k.as_str()) {
            continue;
        }
        match k.as_str() {
            "media-adv" => media_advisory(out, v, i),
            _ if v.is_object() || v.is_array() => {
                line(out, i, &format!("{k}:"));
                generic(out, v, i + 1);
            }
            _ => {}
        }
    }
}

fn media_advisory(out: &mut String, m: &Value, indent: usize) {
    if is_err(m) || m.get("current_link").is_none() {
        return line(out, indent, "-- Unparseable Media Advisory message");
    }
    line(
        out,
        indent,
        &format!("Media Advisory, version {}:", int(m, "version")),
    );
    let c = m.get("current_link").cloned().unwrap_or(Value::Null);
    let state = if c
        .get("established")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "established"
    } else {
        "lost"
    };
    line(
        out,
        indent + 1,
        &format!(
            "Link {} {state} at {} UTC",
            text_of(&c, "descr"),
            time_of(c.get("time"))
        ),
    );
    let links: Vec<&str> = m
        .get("links_avail")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|l| text_of(l, "descr"))
        .collect();
    line(
        out,
        indent + 1,
        &format!("Available links: {}", links.join(", ")),
    );
    let text = text_of(m, "text");
    if !text.is_empty() {
        line(out, indent + 1, &format!("Text: {text}"));
    }
}

/// Any decoded content without a layout of its own: one field per line.
fn generic(out: &mut String, v: &Value, indent: usize) {
    let scalar = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                if v.is_object() || v.is_array() {
                    line(out, indent, &format!("{k}:"));
                    generic(out, v, indent + 1);
                } else {
                    line(out, indent, &format!("{k}: {}", scalar(v)));
                }
            }
        }
        Value::Array(a) => {
            for v in a {
                if v.is_object() || v.is_array() {
                    line(out, indent, "-");
                    generic(out, v, indent + 1);
                } else {
                    line(out, indent, &format!("- {}", scalar(v)));
                }
            }
        }
        other => line(out, indent, &scalar(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hexdump_rows_are_laid_out_as_dumphfdl_lays_them_out() {
        let mut out = String::new();
        let data: Vec<u8> = (0x30..0x44).collect();
        hexdump(&mut out, &data, 1);
        assert_eq!(
            out,
            " 30 31 32 33 34 35 36 37  38 39 3a 3b 3c 3d 3e 3f  |01234567 89:;<=>?|\n \
             40 41 42 43                                       |@ABC             |\n"
        );
    }

    #[test]
    fn the_time_is_rounded_to_milliseconds_with_carry() {
        use chrono::TimeZone;
        let t = chrono::Utc
            .with_ymd_and_hms(2026, 12, 13, 7, 19, 59)
            .unwrap()
            + chrono::Duration::microseconds(999_600);
        assert_eq!(
            timestamp(
                t,
                TextOptions {
                    utc: true,
                    milliseconds: false
                }
            ),
            "2026-12-13 07:19:59 GMT"
        );
        assert_eq!(
            timestamp(
                t,
                TextOptions {
                    utc: true,
                    milliseconds: true
                }
            ),
            "2026-12-13 07:20:00.000 GMT"
        );
        let t = chrono::Utc
            .with_ymd_and_hms(2026, 12, 13, 7, 19, 24)
            .unwrap()
            + chrono::Duration::microseconds(14_226);
        assert_eq!(
            timestamp(
                t,
                TextOptions {
                    utc: true,
                    milliseconds: true
                }
            ),
            "2026-12-13 07:19:24.014 GMT"
        );
    }

    #[test]
    fn acars_and_a_media_advisory_read_as_libacars_writes_them() {
        let a = serde_json::json!({
            "err": false, "crc_ok": true, "more": false, "reassembly": "skipped", "reg": ".EC-NDR", "mode": "2",
            "label": "SA", "blk_id": "1", "ack": "!", "flight": "IB0124", "msg_num": "S02", "msg_num_seq": "A",
            "msg_text": "0LV211842SH/",
            "media-adv": { "err": false, "version": 0,
                "current_link": { "code": "V", "descr": "VHF ACARS", "established": false, "time": { "hour": 21, "min": 18, "sec": 42 } },
                "links_avail": [ { "code": "S", "descr": "Default SATCOM" }, { "code": "H", "descr": "HF" } ] }
        });
        let mut out = String::new();
        acars(&mut out, &a, 2);
        assert_eq!(
            out,
            "  ACARS:\n   Reassembly: skipped\n   Reg: .EC-NDR Flight: IB0124\n   \
             Mode: 2 Label: SA Blk id: 1 More: 0 Ack: ! Msg num: S02A\n   Message:\n    0LV211842SH/\n   \
             Media Advisory, version 0:\n    Link VHF ACARS lost at 21:18:42 UTC\n    Available links: Default SATCOM, HF\n"
        );
        // An uplink block has no flight or message number.
        let up = serde_json::json!({ "err": false, "crc_ok": true, "more": false, "reassembly": "skipped",
            "reg": ".EC-NDR", "mode": "2", "label": "_d", "blk_id": "Z", "ack": "1", "msg_text": "" });
        let mut out = String::new();
        acars(&mut out, &up, 2);
        assert_eq!(out, "  ACARS:\n   Reassembly: skipped\n   Reg: .EC-NDR\n   Mode: 2 Label: _d Blk id: Z More: 0 Ack: 1\n");
    }
}
