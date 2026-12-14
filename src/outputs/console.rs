//! Console output: human-readable one-liners (or raw JSON) per message.

use std::sync::Arc;
use tokio::sync::broadcast;
use xng_types::{Message, MessageBody};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleFormat {
    /// Human-readable one-liners.
    Pretty,
    /// One JSON object per line.
    Json,
    /// No console output at all (embedders such as the desktop app, which
    /// show messages in their own UI). [`format_message`] treats it as
    /// `Pretty`.
    Off,
}

/// Best-effort one-liner from the decoded application layer JSON.
fn app_summary(app: &serde_json::Value) -> Option<String> {
    let app = xng_acars::structured_app(app);
    match app.get("app")?.as_str()? {
        "adsc" => serde_json::from_value::<xng_acars::adsc::AdscMessage>(app.clone()).ok()?.summary(),
        "cpdlc" => {
            // Decoded element text when available, IMI fallback otherwise.
            if let Some(text) = app.get("text").and_then(|t| t.as_str()) {
                let partial = app.get("complete").and_then(|m| m.as_bool()) == Some(false);
                Some(format!("CPDLC {text}{}", if partial { " (partial)" } else { "" }))
            } else {
                Some(format!("CPDLC {}", app.get("imi")?.as_str()?))
            }
        }
        "media_advisory" => {
            let link = app.get("current_link_name")?.as_str()?;
            let state = if app.get("established")?.as_bool()? { "established" } else { "lost" };
            let mut s = format!("MEDIA-ADV {link} {state} at {}", app.get("time")?.as_str()?);
            if let Some(names) = app.get("available_names").and_then(|v| v.as_array()) {
                let names: Vec<&str> = names.iter().filter_map(|n| n.as_str()).collect();
                if names.is_empty() {
                    s.push_str(", no link available");
                } else {
                    s.push_str(&format!(", {} available", names.join(", ")));
                }
            }
            Some(s)
        }
        "military" => {
            let mut s = format!("MIL {}", app.get("kind")?.as_str()?);
            if let Some(c) = app.get("callsign").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {c}"));
            }
            if let Some(m) = app.get("mission").and_then(|v| v.get("value")).and_then(|v| v.as_str()) {
                s.push_str(&format!(" msn {m}"));
            }
            if let (Some(d), Some(a)) = (
                app.get("departure").and_then(|v| v.as_str()),
                app.get("arrival").and_then(|v| v.as_str()),
            ) {
                s.push_str(&format!(" {d}->{a}"));
            }
            Some(s)
        }
        "loadsheet" => {
            let mut s = match app.get("kind")?.as_str()? {
                "acceptance" => "LOADSHEET ACCEPT".to_owned(),
                "request" => "LOADSHEET REQ".to_owned(),
                _ => "LOADSHEET".to_owned(),
            };
            for key in ["status", "flight_number"] {
                if let Some(v) = app.get(key).and_then(|v| v.as_str()) {
                    s.push_str(&format!(" {v}"));
                }
            }
            if let (Some(d), Some(a)) = (
                app.get("departure").and_then(|v| v.as_str()),
                app.get("arrival").and_then(|v| v.as_str()),
            ) {
                s.push_str(&format!(" {d}->{a}"));
            }
            for (key, name) in [("zfw", "ZFW"), ("tow", "TOW"), ("pax_total", "PAX")] {
                if let Some(v) = app.get(key).and_then(|v| v.as_i64()) {
                    s.push_str(&format!(" {name} {v}"));
                }
            }
            Some(s)
        }
        "gate" => {
            let mut s = match app.get("kind")?.as_str()? {
                "gate_change" => "GATE CHANGE".to_owned(),
                "gate_assign" => "GATE ASSIGN".to_owned(),
                "departure_gate" => "DEPARTURE GATE".to_owned(),
                _ => "ARRIVAL GATE".to_owned(),
            };
            let field = |k: &str| app.get(k).and_then(|v| v.as_str());
            if let Some(f) = field("flight_number") {
                s.push_str(&format!(" {f}"));
            }
            match (field("departure"), field("arrival")) {
                (Some(d), Some(a)) => s.push_str(&format!(" {d}->{a}")),
                (Some(a), None) | (None, Some(a)) => s.push_str(&format!(" {a}")),
                (None, None) => {}
            }
            if let Some(d) = field("departure_gate") {
                s.push_str(&format!(" dep gate {d}"));
            }
            s.push_str(&format!(" gate {}", app.get("gate")?.as_str()?));
            Some(s)
        }
        _ => None,
    }
}

/// Optional ground-station name table (hex AVLC address → name),
/// loaded once from --gs-file.
static GS_NAMES: std::sync::OnceLock<std::collections::HashMap<String, String>> =
    std::sync::OnceLock::new();

/// Load a JSON object file mapping hex addresses to names.
pub fn load_gs_names(path: &std::path::Path) -> anyhow::Result<()> {
    let map: std::collections::HashMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let _ = GS_NAMES.set(map);
    Ok(())
}

fn gs_name(addr: &str) -> Option<&'static str> {
    GS_NAMES.get()?.get(addr).map(String::as_str)
}

pub fn format_message(msg: &Message, fmt: ConsoleFormat) -> String {
    match fmt {
        ConsoleFormat::Json => serde_json::to_string(msg).unwrap_or_else(|e| format!("<serialize error: {e}>")),
        ConsoleFormat::Pretty | ConsoleFormat::Off => format!(
            "{} [{}] {:.3} MHz {}",
            msg.timestamp.format("%H:%M:%S%.3f"),
            msg.mode,
            msg.frequency_hz as f64 / 1e6,
            summary(msg)
        ),
    }
}

/// The body of a pretty console line — what was decoded, without the
/// time / mode / frequency prefix. Front ends that show those in their own
/// columns (the desktop app) use this directly.
pub fn summary(msg: &Message) -> String {
    let quality = if msg.decode.crc_ok { "ok" } else { "BAD" };
    match &msg.body {
        MessageBody::Acars(a) => {
            let tail = a.tail.as_deref().unwrap_or("-");
            let flight = a.flight.as_deref().unwrap_or("-");
            let text = if a.text.is_empty() { String::new() } else { format!(" | {}", a.text.replace('\n', "·")) };
            let app = a.app.as_ref().and_then(app_summary).map(|s| format!(" [{s}]")).unwrap_or_default();
            format!("ACARS {} {} lbl={} {}{}{}", tail, flight, a.label, quality, text, app)
        }
        MessageBody::Ais { nmea, msg_type, mmsi, details } => {
            let mut s = format!(
                "AIS type={} mmsi={}",
                msg_type.map_or("?".into(), |t| t.to_string()),
                mmsi.map_or("?".into(), |m| m.to_string()),
            );
            if let Some(d) = details {
                for (key, label) in [
                    ("name", "name"),
                    ("text", "txt"),
                    ("destination", "dest"),
                    ("nav_status", "status"),
                    ("distress", "DISTRESS"),
                ] {
                    if let Some(v) = d.get(key).and_then(|v| v.as_str()) {
                        s.push_str(&format!(" {label}={v}"));
                    }
                }
                if let (Some(lat), Some(lon)) = (
                    d.get("lat").and_then(|v| v.as_f64()),
                    d.get("lon").and_then(|v| v.as_f64()),
                ) {
                    s.push_str(&format!(" pos={lat:.5},{lon:.5}"));
                }
                if let Some(v) = d.get("sog_kt").and_then(|v| v.as_f64()) {
                    s.push_str(&format!(" sog={v}kt"));
                }
                // Application-specific message (DAC/FID binary, e.g. Inland AIS).
                if let (Some(dac), Some(fid)) = (
                    d.get("dac").and_then(|v| v.as_u64()),
                    d.get("fid").and_then(|v| v.as_u64()),
                ) {
                    s.push_str(&format!(" asm={dac}/{fid}"));
                }
            }
            s.push_str(&format!(" {}", nmea.first().map(String::as_str).unwrap_or("")));
            s
        }
        MessageBody::ModeS {
            df,
            icao,
            callsign,
            altitude_ft,
            squawk,
            lat,
            lon,
            speed_kt,
            speed_type,
            track_deg,
            vertical_rate_fpm,
            comm_b,
            adsb_status,
        } => {
            let mut s = format!("MODE-S df={} icao={}", df, icao.as_deref().unwrap_or("-"));
            if let Some(c) = callsign {
                s.push_str(&format!(" ident={c}"));
            }
            if let Some(sq) = squawk {
                s.push_str(&format!(" squawk={sq}"));
            }
            if let Some(a) = altitude_ft {
                s.push_str(&format!(" alt={a}ft"));
            }
            if let (Some(la), Some(lo)) = (lat, lon) {
                s.push_str(&format!(" pos={la:.5},{lo:.5}"));
            }
            if let Some(v) = speed_kt {
                s.push_str(&format!(" {}={v:.0}kt", speed_type.as_deref().unwrap_or("GS").to_lowercase()));
            }
            if let Some(t) = track_deg {
                s.push_str(&format!(" trk={t:.0}"));
            }
            if let Some(vr) = vertical_rate_fpm {
                s.push_str(&format!(" vr={vr:+}fpm"));
            }
            if let Some(cb) = comm_b {
                if let Some(b) = cb.get("bds").and_then(|v| v.as_str()) {
                    s.push_str(&format!(" bds={b}"));
                }
                if let Some(c) = cb.get("callsign").and_then(|v| v.as_str()) {
                    s.push_str(&format!(" ident={c}"));
                }
                if let Some(a) = cb.get("selected_altitude_mcp") {
                    s.push_str(&format!(" sel_alt={a}ft"));
                }
                if let Some(h) = cb.get("magnetic_heading").and_then(|v| v.as_f64()) {
                    s.push_str(&format!(" hdg={h:.0}"));
                }
                // BDS 3,0 ACAS resolution advisory (safety-critical).
                if cb.get("issued_ra").and_then(|v| v.as_bool()) == Some(true) {
                    s.push_str(" ACAS-RA");
                    if cb.get("sense_reversal").and_then(|v| v.as_bool()) == Some(true) {
                        s.push_str("(rev)");
                    }
                }
                // BDS 4,4 meteorological routine air report.
                if let Some(ws) = cb.get("wind_speed").and_then(|v| v.as_f64()) {
                    let wd = cb.get("wind_direction").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    s.push_str(&format!(" wind={wd:.0}°/{ws:.0}kt"));
                }
                if let Some(t) = cb.get("static_air_temperature").and_then(|v| v.as_f64()) {
                    s.push_str(&format!(" oat={t:.0}°C"));
                }
            }
            if let Some(st) = adsb_status {
                if let Some(em) = st.get("emergency").and_then(|v| v.as_str()) {
                    if em != "none" {
                        s.push_str(&format!(" EMERGENCY={em}"));
                    }
                }
                if let Some(v) = st.get("version").and_then(|v| v.as_u64()) {
                    s.push_str(&format!(" adsbv={v}"));
                }
                if let Some(n) = st.get("nac_p").and_then(|v| v.as_u64()) {
                    s.push_str(&format!(" nacp={n}"));
                }
                // TC29 target state: selected alt/heading + autopilot modes.
                if st.get("subtype").and_then(|v| v.as_str()) == Some("target_state") {
                    if let Some(a) = st.get("selected_altitude").and_then(|v| v.as_f64()) {
                        s.push_str(&format!(" sel_alt={a:.0}ft"));
                        if let Some(src) = st.get("selected_altitude_source").and_then(|v| v.as_str()) {
                            s.push_str(&format!("({src})"));
                        }
                    }
                    if let Some(h) = st.get("selected_heading").and_then(|v| v.as_f64()) {
                        s.push_str(&format!(" sel_hdg={h:.0}"));
                    }
                    let modes: Vec<&str> = [
                        ("autopilot", "AP"),
                        ("vnav_mode", "VNAV"),
                        ("approach_mode", "APP"),
                        ("lnav_mode", "LNAV"),
                    ]
                    .iter()
                    .filter(|(k, _)| st.get(*k).and_then(|v| v.as_bool()) == Some(true))
                    .map(|(_, l)| *l)
                    .collect();
                    if !modes.is_empty() {
                        s.push_str(&format!(" [{}]", modes.join("/")));
                    }
                }
                // TC28 ACAS RA broadcast / DF18 TIS-B·ADS-R source tag.
                if st.get("acas_ra").and_then(|v| v.as_bool()) == Some(true) {
                    s.push_str(" ACAS-RA");
                }
                if let Some(src) = st.get("source").and_then(|v| v.as_str()) {
                    s.push_str(&format!(" src={src}"));
                }
            }
            s
        }
        MessageBody::Iridium { kind, details } => {
            let mut s = format!("IRIDIUM {kind}");
            let g = |k: &str| details.get(k);
            let gs = |k: &str| details.get(k).and_then(|v| v.as_str());

            // Sub-frame classification — the single most useful label.
            // IP-channel bursts decode to IIP/IIQ/IIR/IIU and voice
            // bursts to VOC/VDA/VO6/VOD/VOZ; surface it right after the
            // kind so "ip-data"/"voice" stop reading as opaque.
            for key in ["ip_frame", "voice_type"] {
                if let Some(v) = gs(key) {
                    s.push_str(&format!(" {v}"));
                }
            }
            // IP / VDA ARQ header type (ack-idle / data).
            if let Some(t) = gs("ip_type") {
                s.push_str(&format!(" {t}"));
            }
            // Satellite / beam (IRA ring alerts, IBC broadcast).
            for key in ["sat", "beam"] {
                if let Some(v) = g(key) {
                    s.push_str(&format!(" {key}={v}"));
                }
            }
            // IBC broadcast specifics: timeslot, broadcast clock and
            // the count of channel assignments it carries.
            if kind == "broadcast" {
                if let Some(slot) = g("slot") {
                    s.push_str(&format!(" slot={slot}"));
                }
                if let Some(t) = g("iri_time_unix").and_then(|v| v.as_f64()) {
                    if let Some(dt) = chrono::DateTime::from_timestamp(t as i64, 0) {
                        s.push_str(&format!(" time={}", dt.format("%H:%M:%S")));
                    }
                }
                if let Some(a) = g("assignments").and_then(|v| v.as_array()) {
                    s.push_str(&format!(" asn={}", a.len()));
                }
            }
            // IMS pager: group, identity, format, sequence.
            if let Some(grp) = gs("group") {
                s.push_str(&format!(" grp={grp}"));
            }
            if let Some(ric) = details.pointer("/body/ric").or_else(|| g("ric")) {
                s.push_str(&format!(" ric={ric}"));
            }
            if let Some(fmt) = details.pointer("/body/format") {
                s.push_str(&format!(" fmt={fmt}"));
            }
            // Sequence/ack: IP & VDA carry top-level seq/ack; pager
            // sequence lives under /body. IIQ carries a 13-bit counter.
            if let Some(seq) = g("seq").or_else(|| details.pointer("/body/seq")) {
                s.push_str(&format!(" seq={seq}"));
            }
            if let Some(ack) = g("ack") {
                s.push_str(&format!(" ack={ack}"));
            }
            if let Some(ctr) = g("counter") {
                s.push_str(&format!(" ctr={ctr}"));
            }
            if let Some(rs) = g("rs_corrected") {
                s.push_str(&format!(" rs={rs}"));
            }
            // Position (IRA / mt-position).
            if let (Some(lat), Some(lon)) = (
                g("lat").and_then(|v| v.as_f64()),
                g("lon").and_then(|v| v.as_f64()),
            ) {
                s.push_str(&format!(" pos={lat:.2},{lon:.2}"));
            }
            // LCW control word carried by every duplex burst
            // (maint/acchl/hndof) — show its control type unless silent.
            if let Some(ty) = details.pointer("/lcw/type").and_then(|v| v.as_str()) {
                let code = details.pointer("/lcw/code");
                let code_s = code
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .or_else(|| {
                        code.and_then(|v| v.get("code"))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                    });
                match code_s {
                    Some(c) if c != "<silent>" => s.push_str(&format!(" lcw={ty}:{c}")),
                    None => s.push_str(&format!(" lcw={ty}")),
                    _ => {}
                }
            }
            // Decoded text payloads: pager ASCII / reassembled page /
            // IP-or-VDA ASCII / pager BCD digits.
            let text = details
                .pointer("/body/text")
                .or_else(|| g("text"))
                .or_else(|| g("data_ascii"))
                .or_else(|| details.pointer("/body/digits"))
                .and_then(|v| v.as_str())
                .filter(|t| !t.is_empty());
            if let Some(t) = text {
                s.push_str(&format!(" | {t}"));
            }
            // Multi-part page progress (1-based).
            if let (Some(ctr), Some(ctrm)) = (
                details.pointer("/body/ctr").and_then(|v| v.as_u64()),
                details.pointer("/body/ctr_max").and_then(|v| v.as_u64()),
            ) {
                if ctrm > 0 {
                    s.push_str(&format!(" [{}/{}]", ctr + 1, ctrm + 1));
                }
            }
            if let Some(p) = g("pages").and_then(|v| v.as_array()) {
                s.push_str(&format!(" pages={}", p.len()));
            }
            // Recovered plaintext credentials (PPP-PAP / HTTP Basic-Auth).
            if let Some(creds) = g("credentials").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
                if let Some(u) = creds[0].get("username").and_then(|v| v.as_str()) {
                    s.push_str(&format!(" creds={u}/****"));
                }
            }
            s
        }
        MessageBody::Aero { kind, details } => {
            let mut s = format!("AERO {kind}");
            if let Some(svc) = details.get("service").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {svc}"));
            }
            if let Some(ev) = details.get("event").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {ev}"));
            }
            if let Some(sat) = details.get("satellite_id").and_then(|v| v.as_u64()) {
                s.push_str(&format!(" sat={sat}"));
                if let Some(lon) = details.get("longitude_deg").and_then(|v| v.as_f64()) {
                    s.push_str(&format!("@{lon:.1}°"));
                }
            }
            if let (Some(aes), Some(ges)) = (
                details.get("aes_id").and_then(|v| v.as_str()),
                details.get("ges_id").and_then(|v| v.as_u64()),
            ) {
                s.push_str(&format!(" AES:{aes} GES:{ges}"));
            }
            if let (Some(rx), Some(tx)) = (
                details.get("receive_mhz").and_then(|v| v.as_f64()),
                details.get("transmit_mhz").and_then(|v| v.as_f64()),
            ) {
                s.push_str(&format!(" rx:{rx:.4} tx:{tx:.4} MHz"));
            }
            s
        }
        MessageBody::Vdl2 { kind, details } => {
            let addr = |k: &str| {
                details
                    .get(k)
                    .and_then(|a| a.get("addr"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_owned()
            };
            let deco = |a: String| match gs_name(&a) {
                Some(n) => format!("{a}[{n}]"),
                None => a,
            };
            let mut s = format!(
                "VDL2 {} {}→{}",
                kind.to_uppercase(),
                deco(addr("src")),
                deco(addr("dst"))
            );
            if let Some(nr) = details.pointer("/control/nr").and_then(|v| v.as_u64()) {
                s.push_str(&format!(" nr={nr}"));
            }
            if details.get("frmr").is_some() {
                s.push_str(" FRMR");
            }
            if let Some(p) = details.get("protocol").and_then(|v| v.as_str()) {
                s.push_str(&format!(" [{p}]"));
            }
            if let Some(params) = details.get("params").and_then(|v| v.as_array()) {
                let named: Vec<String> = params
                    .iter()
                    .filter_map(|p| {
                        let name = p.get("name")?.as_str()?;
                        match p.get("text").and_then(|t| t.as_str()) {
                            Some(t) => Some(format!("{name}={t}")),
                            None => Some(name.to_string()),
                        }
                    })
                    .collect();
                if !named.is_empty() {
                    s.push_str(&format!(" | {}", named.join(", ")));
                }
            }
            s
        }
        MessageBody::Hfdl { kind, details } => {
            let mut s = format!("HFDL {kind}");
            for key in ["gs_id", "flight", "icao", "frame_index", "flight_leg", "freq_search_cnt", "reason_text"] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {key}={v}"));
                }
            }
            if let (Some(lat), Some(lon)) =
                (details.get("lat").and_then(|v| v.as_f64()), details.get("lon").and_then(|v| v.as_f64()))
            {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            s
        }
        MessageBody::StdC { name, text, details } => {
            let svc = details.get("service").and_then(|v| v.as_str()).unwrap_or("");
            let pri = details.get("priority").and_then(|v| v.as_str()).unwrap_or("");
            let mut s = format!("STD-C {name}");
            if !svc.is_empty() {
                s.push_str(&format!(" {svc}"));
            }
            if !pri.is_empty() {
                s.push_str(&format!(" [{pri}]"));
            }
            if let Some(u) = details.get("utc_time").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {u}"));
            }
            if let Some(les) = details.get("les_name").and_then(|v| v.as_str()) {
                s.push_str(&format!(" LES={les}"));
            }
            if let Some(shape) = details.pointer("/area/shape").and_then(|v| v.as_str()) {
                s.push_str(&format!(" area={shape}"));
            }
            if let Some(t) = text {
                s.push_str(&format!(" | {}", t.replace('\n', "·")));
            }
            s
        }
        // --- new decode cores (kind + details JSON) -------------------
        MessageBody::Uat { kind, details } => {
            let mut s = format!("UAT {}", kind.to_uppercase());
            for key in ["address", "icao", "callsign", "emitter_category", "ground_speed", "true_track", "altitude", "geometric_altitude", "nic", "product_count"] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {key}={v}"));
                }
            }
            if let (Some(lat), Some(lon)) =
                (details.get("lat").and_then(|v| v.as_f64()), details.get("lon").and_then(|v| v.as_f64()))
            {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            // FIS-B uplink: name the products it carries, with the radar
            // block count and the first overlay shape or report line.
            if let Some(frames) = details.get("info_frames").and_then(|v| v.as_array()) {
                for p in frames.iter().filter_map(|f| f.get("fisb")) {
                    let id = p.get("product_id").and_then(|v| v.as_u64()).unwrap_or(0);
                    s.push_str(&format!(" [{id}"));
                    if let Some(blocks) = p.pointer("/nexrad/blocks").and_then(|v| v.as_array()) {
                        s.push_str(&format!(" NEXRAD {} block(s)", blocks.len()));
                    } else if let Some(g) = p.pointer("/overlay/graphic_records/0") {
                        let shape = g.get("geometry").and_then(|v| v.as_str()).unwrap_or("shape");
                        let n = g.get("vertices").and_then(|v| v.as_array()).map_or(0, |v| v.len());
                        s.push_str(&format!(" {shape} {n} pt"));
                    } else if let Some(t) = p
                        .pointer("/overlay/text_records/0/text")
                        .or_else(|| p.pointer("/reports/0/text"))
                        .and_then(|v| v.as_str())
                    {
                        let line: String = t.lines().next().unwrap_or("").chars().take(60).collect();
                        s.push_str(&format!(" {line}"));
                    } else if let Some(seg) = p.get("segment") {
                        s.push_str(&format!(
                            " part {}/{}",
                            seg.get("apdu_number").and_then(|v| v.as_u64()).unwrap_or(0),
                            seg.get("product_file_length").and_then(|v| v.as_u64()).unwrap_or(0)
                        ));
                    }
                    s.push(']');
                }
            }
            s
        }
        MessageBody::Sarsat { kind, details } => {
            let mut s = format!("SARSAT {kind}");
            for (key, label) in [("country", "country"), ("hex_id", "id"), ("beacon_id", "id"), ("serial", "sn"), ("aircraft_address", "icao"), ("call_sign", "cs")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                }
            }
            if let (Some(lat), Some(lon)) =
                (details.get("latitude").and_then(|v| v.as_f64()), details.get("longitude").and_then(|v| v.as_f64()))
            {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            s
        }
        MessageBody::Dsc { kind, details } => {
            let mut s = format!("DSC {}", kind.to_uppercase());
            for (key, label) in [("category", "cat"), ("from", "from"), ("to", "to"), ("nature", "nature"), ("telecommand1", "tc"), ("frequency", "freq")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                }
            }
            if let (Some(lat), Some(lon)) =
                (details.get("lat").and_then(|v| v.as_f64()), details.get("lon").and_then(|v| v.as_f64()))
            {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            s
        }
        MessageBody::Navtex { kind, details } => {
            let mut s = format!("NAVTEX [{kind}]");
            for (key, label) in [("station", "stn"), ("subject_category", "subj"), ("message_number", "#")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                }
            }
            if let Some(t) = details.get("text").and_then(|v| v.as_str()) {
                let t = t.trim();
                if !t.is_empty() {
                    s.push_str(&format!(" | {}", t.replace('\n', "·")));
                }
            }
            s
        }
        MessageBody::Sonde { kind, details } => {
            let mut s = format!("SONDE {}", kind.to_uppercase());
            for (key, label) in [("serial", "id"), ("frame_num", "frame"), ("battery_v", "batt")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={v}"));
                }
            }
            if let Some(fix) = super::sonde_summary::sonde_fix(details) {
                s.push_str(&format!(" pos={:.4},{:.4}", fix.lat, fix.lon));
                if let Some(alt) = fix.alt_m {
                    s.push_str(&format!(" {alt:.0}m"));
                }
                if let Some(climb) = fix.climb_ms {
                    s.push_str(&format!(" {climb:+.1}m/s"));
                }
                if let Some(sv) = fix.num_sv {
                    s.push_str(&format!(" sv={sv}"));
                }
            } else {
                s.push_str(" no fix");
            }
            if let Some(t) = details.get("temp_c").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" T={t:.1}C"));
            }
            if let Some(rh) = details.get("humidity_pct").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" RH={rh:.0}%"));
            }
            if let Some(p) = details.get("pressure_hpa").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" P={p:.1}hPa"));
            }
            if details.get("burst").and_then(|v| v.as_bool()) == Some(true) {
                s.push_str(" BURST");
            }
            if details.get("encrypted").and_then(|v| v.as_bool()) == Some(true) {
                s.push_str(" encrypted");
            }
            s
        }
        MessageBody::AdsL { kind, details } => {
            let text = |k: &str| details.get(k).and_then(|v| v.as_str());
            let num = |k: &str| details.get(k).and_then(|v| v.as_f64());
            let mut s = format!("ADS-L {kind}");
            if let Some(a) = text("address") {
                s.push_str(&format!(" {}:{a}", text("address_type").unwrap_or("?")));
            }
            if let Some(c) = text("aircraft_category") {
                s.push_str(&format!(" {c}"));
            }
            if let (Some(lat), Some(lon)) = (num("lat"), num("lon")) {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            if let Some(v) = num("alt_hae_m") {
                s.push_str(&format!(" alt={v:.0}m"));
            }
            if let Some(v) = num("ground_speed_mps") {
                s.push_str(&format!(" gs={v:.1}m/s"));
            }
            if let Some(v) = num("track_deg") {
                s.push_str(&format!(" trk={v:.0}"));
            }
            if let Some(v) = num("vertical_rate_mps") {
                s.push_str(&format!(" vs={v:+.1}m/s"));
            }
            if let Some(e) = text("emergency").filter(|e| !matches!(*e, "undefined" | "no_emergency")) {
                s.push_str(&format!(" EMERGENCY={e}"));
            }
            if let Some(st) = text("uplink_station") {
                s.push_str(&format!(" via={st}"));
            }
            // Status: what the device can hear.
            if let Some(m) = text("m_band_receive") {
                s.push_str(&format!(
                    " rx m={m} ldr={} hdr={} v{}",
                    text("o_band_ldr_receive").unwrap_or("?"),
                    text("o_band_hdr_receive").unwrap_or("?"),
                    details.get("max_protocol_version").and_then(|v| v.as_u64()).unwrap_or(0),
                ));
            }
            if let (Some(k), Some(v)) = (text("info_key"), text("info_value")) {
                s.push_str(&format!(" {k}={v:?}"));
            }
            if let Some(b) = text("band") {
                s.push_str(&format!(" [{b}]"));
            }
            s
        }
        MessageBody::Ft8 { details, .. } => {
            // The line WSJT-X prints: SNR, time offset, audio frequency, text.
            let num = |k: &str| details.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let text = |k: &str| details.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let mut s = format!("{} {:>3} {:>4.1} {:>4.0}  {}", text("protocol"), num("snr_db"), num("dt_s"), num("audio_hz"), text("text"));
            if let Some(aid) = details.get("aid").and_then(|v| v.as_str()) {
                s.push_str(&format!("  ({aid})"));
            }
            s
        }
        MessageBody::Wspr { details, .. } => {
            // As wsprd prints: SNR, time offset, frequency, drift, message.
            let num = |k: &str| details.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let mut s = format!(
                "WSPR {:>3} {:>4.1} {:.6} {:>2}  {}",
                num("snr_db"),
                num("dt_s"),
                num("rf_hz") / 1e6,
                num("drift_hz"),
                details.get("text").and_then(|v| v.as_str()).unwrap_or("")
            );
            if let Some(aid) = details.get("aid").and_then(|v| v.as_str()) {
                s.push_str(&format!("  ({aid})"));
            }
            s
        }
        MessageBody::Itc { kind, details } => {
            let text = |k: &str| details.get(k).and_then(|v| v.as_str());
            let num = |k: &str| details.get(k).and_then(|v| v.as_f64());
            let mut s = format!("ITC {kind} {}", text("rate").unwrap_or(""));
            match kind.as_str() {
                "beacon" => {
                    if let (Some(id), Some(lat), Some(lon)) = (text("radio_id"), num("latitude"), num("longitude")) {
                        s.push_str(&format!(" base={id} {lat:.5},{lon:.5}"));
                    }
                    if let Some(ch) = num("channel") {
                        s.push_str(&format!(" ch={ch}"));
                    }
                    if let Some(list) = details.get("channel_list") {
                        s.push_str(&format!(" list={list}"));
                    }
                }
                "wayside" | "wayside_response" => {
                    if let Some(w) = text("wayside") {
                        s.push_str(&format!(" wiu={w}"));
                    }
                    if let Some(rr) = text("railroad_mark") {
                        s.push_str(&format!(" rr={rr}"));
                    }
                    if let Some(n) = text("unit_name") {
                        s.push_str(&format!(" \"{n}\""));
                    }
                    if let Some(st) = text("status") {
                        s.push_str(&format!(" status={st}"));
                    }
                    if let Some(sum) = text("summary").filter(|t| !t.is_empty()) {
                        s.push_str(&format!(" {sum}"));
                        if text("layout") == Some("guessed") {
                            s.push_str(" (layout guessed)");
                        }
                    }
                    match details.get("changed").and_then(|v| v.as_bool()) {
                        Some(true) => s.push_str(" changed"),
                        Some(false) => s.push_str(" unchanged"),
                        None => {}
                    }
                }
                "time" => {
                    if let (Some(id), Some(t)) = (text("radio_id"), text("time_utc")) {
                        s.push_str(&format!(" base={id} {t}"));
                    }
                }
                "control" => {
                    if let Some(id) = text("radio_id") {
                        s.push_str(&format!(" base={id} seq={}", num("sequence").unwrap_or(0.0)));
                    }
                    match details.get("grants").and_then(|v| v.as_array()) {
                        Some(g) if !g.is_empty() => {
                            let list: Vec<String> = g
                                .iter()
                                .map(|e| format!("{}:{}", e["radio_id"].as_str().unwrap_or("?"), e["amount"]))
                                .collect();
                            s.push_str(&format!(" grants={}", list.join(",")));
                        }
                        Some(_) => s.push_str(" no grants"),
                        None => s.push_str(&format!(" slots={}", text("slot_data").unwrap_or(""))),
                    }
                }
                "unicast" => {
                    if let (Some(t), Some(r)) = (text("transmitter"), text("receiver")) {
                        s.push_str(&format!(" {t}>{r}"));
                    }
                    if let Some(l) = text("locomotive") {
                        s.push_str(&format!(" loco={l}"));
                    }
                    if let Some(n) = num("message_number") {
                        s.push_str(&format!(" msg={n}"));
                        if let Some(name) = text("message_name") {
                            s.push_str(&format!(" ({name})"));
                        }
                    }
                    // Where this packet sits in its fragment: segments
                    // received of the total, and whether it is whole now.
                    match (num("fragment_segments_received"), num("fragment_segments")) {
                        (Some(got), Some(of)) => {
                            let whole = details.get("fragment_complete").and_then(|v| v.as_bool()) == Some(true);
                            let parts = num("fragment_packets").unwrap_or(1.0);
                            if whole && parts > 1.0 {
                                s.push_str(&format!(" joined from {parts} packets"));
                            } else if !whole {
                                s.push_str(&format!(" part {got}/{of} segments"));
                            }
                            if details.get("message_crc_ok").and_then(|v| v.as_bool()) == Some(true) {
                                s.push_str(" crc ok");
                            }
                        }
                        _ => {
                            if let (Some(q), Some(n)) = (num("sequence"), num("segments")) {
                                s.push_str(&format!(" segments {q}..{}", q + n));
                            }
                        }
                    }
                    if let Some(t) = text("text") {
                        s.push_str(&format!(" · {t}"));
                    }
                }
                "slot_request" | "ack" | "acquisition" => {
                    if let (Some(t), Some(r)) = (text("transmitter"), text("receiver")) {
                        s.push_str(&format!(" {t}>{r}"));
                    }
                }
                _ => {
                    s.push_str(&format!(" type={} data={}", text("packet_type").unwrap_or("?"), text("payload").unwrap_or("")));
                }
            }
            s
        }
        MessageBody::Atcs { kind, details } => {
            let mut s = format!("ATCS {kind}");
            for (key, label) in [("source", "src"), ("destination", "dst"), ("channel_group", "grp"), ("send_seq", "ps"), ("recv_seq", "pr")] {
                // Addresses read better with their fields apart.
                let dotted = details.get(format!("{key}_dotted").as_str()).filter(|v| v.is_string());
                if let Some(v) = dotted.or_else(|| details.get(key)) {
                    if !v.is_null() {
                        s.push_str(&format!(" {label}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                    }
                }
            }
            if let Some(mark) = ["source_railroad_mark", "destination_railroad_mark"]
                .iter()
                .find_map(|k| details.get(*k).and_then(|v| v.as_str()))
                .filter(|m| !m.is_empty())
            {
                s.push_str(&format!(" rr={mark}"));
            }
            if let Some(label) = details.get("label").and_then(|v| v.as_str()) {
                s.push_str(&format!(" label={label}"));
                // Code line traffic already says what it is in the kind.
                if let Some(name) = details.get("label_name").and_then(|v| v.as_str()).filter(|_| details.get("code_line").is_none()) {
                    s.push_str(&format!(" ({name})"));
                }
            }
            if let Some(n) = details.get("message_number") {
                s.push_str(&format!(" msg={n}"));
            }
            if let Some(bytes) = details.get("code_line_bytes").and_then(|v| v.as_str()).filter(|b| !b.is_empty()) {
                let list = |key: &str| {
                    details.get(key).and_then(|v| v.as_array()).map(|a| {
                        a.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",")
                    })
                };
                s.push_str(&format!(" bits={bytes} set=[{}]", list("bits_set").unwrap_or_default()));
                match (list("bits_turned_on"), list("bits_turned_off")) {
                    (Some(on), Some(off)) if on.is_empty() && off.is_empty() => s.push_str(" unchanged"),
                    (Some(on), Some(off)) => s.push_str(&format!(" on=[{on}] off=[{off}]")),
                    _ => {}
                }
            }
            if let Some(a) = details.get("code_line_address") {
                s.push_str(&format!(" line={a}"));
            }
            // Named fields of the other messages: scalars only, the rest is in the JSON.
            if let Some(fields) = details.get("fields").and_then(|v| v.as_object()) {
                for (k, v) in fields.iter().filter(|(_, v)| !v.is_null() && !v.is_object()) {
                    s.push_str(&format!(" {k}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                }
            }
            if let Some(t) = details.get("text").and_then(|v| v.as_str()).filter(|t| !t.is_empty()) {
                s.push_str(&format!(" · {t}"));
            }
            s
        }
        MessageBody::Aprs { kind, details } => {
            let from = details.get("source").and_then(|v| v.as_str()).unwrap_or("?");
            let mut s = format!("APRS {from} [{kind}]");
            if let (Some(lat), Some(lon)) =
                (details.get("lat").and_then(|v| v.as_f64()), details.get("lon").and_then(|v| v.as_f64()))
            {
                s.push_str(&format!(" pos={lat:.4},{lon:.4}"));
            }
            for (key, label) in [("comment", "·"), ("text", "msg")] {
                if let Some(t) = details.get(key).and_then(|v| v.as_str()) {
                    let t = t.trim();
                    if !t.is_empty() {
                        s.push_str(&format!(" {label} {}", t.replace('\n', "·")));
                    }
                }
            }
            s
        }
        MessageBody::Pocsag { kind, details } => {
            let mut s = format!("POCSAG {kind}");
            for (key, label) in [("capcode", "cap"), ("function", "fn"), ("baud", "bd")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={v}"));
                }
            }
            if let Some(t) = details.get("text").and_then(|v| v.as_str()) {
                let t = t.trim();
                if !t.is_empty() {
                    s.push_str(&format!(" | {}", t.replace('\n', "·")));
                }
            }
            s
        }
        MessageBody::Drone { protocol, kind, details } => {
            let text = |k: &str| details.get(k).and_then(|v| v.as_str()).filter(|t| !t.is_empty());
            let num = |k: &str| details.get(k).and_then(|v| v.as_f64());
            let mut s = format!("DRONE {protocol} {kind} {}", text("id").unwrap_or("?"));
            if let Some(t) = text("ua_type") {
                s.push_str(&format!(" {t}"));
            }
            if let Some(t) = text("status") {
                s.push_str(&format!(" {t}"));
            }
            if let (Some(lat), Some(lon)) = (num("lat"), num("lon")) {
                s.push_str(&format!(" pos={lat:.5},{lon:.5}"));
            }
            for (key, label, unit) in [
                ("alt_geo_m", "alt", "m"),
                ("height_m", "hgt", "m"),
                ("speed_mps", "spd", "m/s"),
                ("track_deg", "trk", "°"),
                ("confidence", "conf", ""),
            ] {
                if let Some(v) = num(key) {
                    s.push_str(&format!(" {label}={v:.1}{unit}"));
                }
            }
            if let Some(op) = details.get("operator") {
                if let Some(id) = op.get("id").and_then(|v| v.as_str()) {
                    s.push_str(&format!(" op={id}"));
                }
                if let (Some(lat), Some(lon)) =
                    (op.get("lat").and_then(|v| v.as_f64()), op.get("lon").and_then(|v| v.as_f64()))
                {
                    s.push_str(&format!(" op-pos={lat:.5},{lon:.5}"));
                }
            }
            if let Some(t) = text("description") {
                s.push_str(&format!(" | {t}"));
            }
            if details.get("emergency").and_then(|v| v.as_bool()) == Some(true) {
                s.push_str(" EMERGENCY");
            }
            s
        }
        MessageBody::Eot { kind, details } => {
            let mut s = format!("{} ", kind.to_uppercase());
            for (key, label) in [("unit_addr", "unit"), ("command_text", "cmd"), ("pressure_psi", "psi"), ("motion", "motion"), ("marker_light", "marker")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={}", v.as_str().map(|x| x.to_string()).unwrap_or_else(|| v.to_string())));
                }
            }
            s
        }
        MessageBody::Flex { kind, details } => {
            let mut s = format!("FLEX {kind}");
            for (key, label) in [("capcode", "cap"), ("frame", "fr"), ("cycle", "cy")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={v}"));
                }
            }
            if let Some(t) = details.get("text").and_then(|v| v.as_str()) {
                let t = t.trim();
                if !t.is_empty() {
                    s.push_str(&format!(" | {}", t.replace('\n', "·")));
                }
            }
            s
        }
        MessageBody::Vdes { kind, details } => {
            let mut s = format!("VDES {kind}");
            for (key, label) in [("mmsi", "mmsi"), ("dest_mmsi", "to"), ("dac", "dac"), ("fid", "fid")] {
                if let Some(v) = details.get(key) {
                    s.push_str(&format!(" {label}={v}"));
                }
            }
            s
        }
        MessageBody::Time { station, details } => {
            let mut s = format!("TIME {station}");
            if details.get("kind").and_then(|v| v.as_str()) == Some("minute_sync") {
                s.push_str(" minute mark");
            } else if let Some(utc) = details.get("utc").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {utc}"));
            } else {
                // Format-B / partial: surface whatever fields decoded.
                for (key, label) in [("year", "yr"), ("day_of_year", "doy"), ("hour", "h"), ("minute", "m"), ("second", "s")] {
                    if let Some(v) = details.get(key) {
                        s.push_str(&format!(" {label}={v}"));
                    }
                }
            }
            if let Some(dut1) = details.get("dut1_s").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" DUT1={dut1:+.1}s"));
            }
            if details.get("leap_pending").and_then(|v| v.as_bool()) == Some(true) {
                s.push_str(" LEAP");
            }
            if let Some(snr) = details.get("snr_db").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" SNR {snr:.0} dB"));
            }
            if let Some(off) = details.get("clock_offset_ms").and_then(|v| v.as_f64()) {
                // Positive: the local clock is ahead of the station.
                s.push_str(&format!(" clock {off:+.1} ms"));
            }
            if details.get("valid").and_then(|v| v.as_bool()) == Some(false) {
                s.push_str(" [unverified]");
            }
            s
        }
        MessageBody::Airband { kind, details } => {
            // "AIRBAND tx_end #12 KSFO Tower 3.8s peak -18.2 dBFS"
            let mut s = format!("AIRBAND {kind}");
            if let Some(tx) = details.get("tx") {
                s.push_str(&format!(" #{tx}"));
            }
            if let Some(l) = details.get("label").and_then(|v| v.as_str()) {
                s.push_str(&format!(" {l}"));
            }
            if let Some(d) = details.get("duration_s").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" {d:.1}s"));
            }
            if let Some(l) = details.get("level_dbfs").and_then(|v| v.as_f64()) {
                s.push_str(&format!(" {l:.1} dBFS"));
            }
            // AIRBAND transcript #12 KSFO Tower: "United 12 cleared to land"
            if let Some(t) = details.get("text").and_then(|v| v.as_str()) {
                s.push_str(&format!(": \"{t}\""));
            }
            s
        }
        MessageBody::Meshtastic { kind, details } => mesh_summary("MESHTASTIC", kind, details),
        MessageBody::MeshCore { kind, details } => mesh_summary("MESHCORE", kind, details),
        MessageBody::Fanet { kind, details } => fanet_summary(kind, details),
        MessageBody::Dme { kind, details } => dme_summary(kind, details),
        MessageBody::Navaid { kind, ident, details } => navaid_summary(kind, ident.as_deref(), details),
        MessageBody::Bluetooth { kind, details } => bluetooth_summary(msg.mode, kind, details),
        MessageBody::Undecoded => format!("FRAME ({} raw bytes)", msg.raw.as_ref().map_or(0, |r| r.len())),
    }
}

/// "DME ident SFO (... ..-. ---) 77X ↔ VOR 113.000 MHz"
/// "DME status 77X reply 2712 pp/s (ident 0) snr 18.4 dB ident SFO"
fn dme_summary(kind: &str, d: &serde_json::Value) -> String {
    let st = |k: &str| d.get(k).and_then(|v| v.as_str());
    let num = |k: &str| d.get(k).and_then(|v| v.as_f64());
    let mut s = format!("DME {kind}");
    if kind == "ident" {
        if let Some(id) = st("ident") {
            s.push_str(&format!(" {id}"));
        }
        if let Some(m) = st("morse") {
            s.push_str(&format!(" ({m})"));
        }
    }
    match (st("channel"), num("spacing_us")) {
        (Some(c), _) => s.push_str(&format!(" {c}")),
        (None, Some(us)) => s.push_str(&format!(" {us:.0}us")),
        _ => {}
    }
    if kind == "status" {
        if let Some(r) = st("role") {
            s.push_str(&format!(" {r}"));
        }
        if let Some(p) = num("pps") {
            s.push_str(&format!(" {p:.0} pp/s"));
        }
        if let Some(p) = num("ident_pps") {
            s.push_str(&format!(" (ident {p:.0})"));
        }
        if let Some(x) = num("snr_db") {
            s.push_str(&format!(" snr {x:.1} dB"));
        }
        if d.get("tacan").and_then(|v| v.as_bool()) == Some(true) {
            s.push_str(" TACAN");
        }
        if let Some(id) = st("last_ident") {
            s.push_str(&format!(" ident {id}"));
        }
    }
    if let (Some(k), Some(f)) = (st("paired_kind"), num("paired_vhf_hz")) {
        s.push_str(&format!(" ↔ {} {:.3} MHz", k.to_ascii_uppercase(), f / 1e6));
    }
    s
}

/// "VOR SAC radial 123.4° ±0.6 C/N0 47 dB-Hz [normal]"
/// "LOC ISAC DDM +0.050 (48 µA) SDM 40% | 2nd carrier -8 dB DDM +0.300 [normal]"
fn navaid_summary(kind: &str, ident: Option<&str>, d: &serde_json::Value) -> String {
    let f = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_f64());
    let label = match kind {
        "vor" => "VOR",
        "localizer" => "LOC",
        "glideslope" => "GS",
        other => other,
    };
    let mut s = label.to_string();
    if let Some(id) = ident {
        s.push_str(&format!(" {id}"));
    }
    if let Some(v) = d.get("vor").filter(|v| !v.is_null()) {
        if let (Some(r), Some(sd)) = (f(v, "radial_deg"), f(v, "radial_std_deg")) {
            s.push_str(&format!(" radial {r:.1}° ±{sd:.1}"));
        }
    }
    if let Some(ils) = d.get("ils").and_then(|v| v.as_array()) {
        for (i, m) in ils.iter().enumerate() {
            let (Some(ddm), Some(ua)) = (f(m, "ddm"), f(m, "ddm_ua")) else { continue };
            if i == 0 {
                s.push_str(&format!(" DDM {ddm:+.3} ({ua:.0} µA)"));
                if let Some(sdm) = f(m, "sdm_pct") {
                    s.push_str(&format!(" SDM {sdm:.0}%"));
                }
            } else {
                let rel = f(m, "relative_db").unwrap_or(0.0);
                s.push_str(&format!(" | 2nd carrier {rel:.0} dB DDM {ddm:+.3}"));
            }
        }
    }
    if let Some(c) = f(d, "cn0_dbhz") {
        s.push_str(&format!(" C/N0 {c:.0} dB-Hz"));
    }
    if let Some(st) = d.get("status").and_then(|v| v.as_str()) {
        s.push_str(&format!(" [{}]", st.replace('_', " ")));
    }
    s
}

/// "BLE adv_ind C4:11:22:33:44:55 (random static) "Tag" [Apple] ch37 #tracker"
/// "BT piconet LAP 5F2A1C UAP 4E DM1 lt_addr 1"
fn bluetooth_summary(mode: xng_types::Mode, kind: &str, d: &serde_json::Value) -> String {
    let st = |k: &str| d.get(k).and_then(|v| v.as_str());
    if mode == xng_types::Mode::BtClassic {
        let mut s = format!("BT {kind}");
        if let Some(a) = st("bd_addr") {
            s.push_str(&format!(" {a}"));
        } else if let Some(lap) = st("lap") {
            s.push_str(&format!(" LAP {lap}"));
            if let Some(uap) = st("uap") {
                s.push_str(&format!(" UAP {uap}"));
            }
        }
        if let Some(t) = st("packet_type") {
            s.push_str(&format!(" {t}"));
        }
        if let Some(c) = d.get("class_of_device").and_then(|c| c.get("major")).and_then(|v| v.as_str()) {
            s.push_str(&format!(" ({c})"));
        }
        if let Some(n) = st("name") {
            s.push_str(&format!(" \"{n}\""));
        }
        return s;
    }
    let mut s = format!("BLE {kind}");
    if let Some(a) = st("address") {
        s.push_str(&format!(" {a}"));
    }
    if let Some(t) = st("address_type") {
        s.push_str(&format!(" ({})", t.replace('_', " ")));
    }
    if let Some(a) = st("advertiser_address").or_else(|| st("target_address")) {
        s.push_str(&format!(" > {a}"));
    }
    if let Some(n) = st("name") {
        s.push_str(&format!(" \"{n}\""));
    }
    if let Some(v) = st("vendor") {
        s.push_str(&format!(" [{v}]"));
    }
    if let Some(c) = d.get("channel").and_then(|v| v.as_u64()) {
        s.push_str(&format!(" ch{c}"));
    }
    for t in d.get("tags").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|t| t.as_str()) {
        s.push_str(&format!(" #{t}"));
    }
    s
}

/// "MESHTASTIC text !a1b2c3d4 > broadcast [LongFast] "hello""
/// "MESHCORE advert Ridge Repeater (repeater) pos=38.68000,-120.99000"
/// "FANET tracking 1103CE (FANET+) paraglider pos=46.50000,8.25000 1500m 37.5km/h -1.2m/s 90° snr=9.5dB"
/// "FANET service 01010B (Skytraxx) pos=47.56550,10.30830 21.5C wind 270°/12.4 km/h gust 40 87% 1013.2hPa"
fn fanet_summary(kind: &str, d: &serde_json::Value) -> String {
    let st = |k: &str| d.get(k).and_then(|v| v.as_str());
    let num = |k: &str| d.get(k).and_then(|v| v.as_f64());
    let mut s = format!("FANET {kind} {}", st("address").unwrap_or("?"));
    if let Some(to) = st("to") {
        s.push_str(&format!(" > {to}"));
    }
    if let Some(m) = st("manufacturer") {
        s.push_str(&format!(" ({m})"));
    }
    if let Some(t) = st("aircraft_type").or_else(|| st("ground_type")).or_else(|| st("subtype")) {
        s.push_str(&format!(" {t}"));
    }
    if let (Some(lat), Some(lon)) = (num("lat"), num("lon")) {
        s.push_str(&format!(" pos={lat:.5},{lon:.5}"));
    }
    if let Some(a) = num("alt_m") {
        s.push_str(&format!(" {a:.0}m"));
    }
    if let Some(v) = num("speed_kmh") {
        s.push_str(&format!(" {v:.1}km/h"));
    }
    if let Some(v) = num("climb_ms") {
        s.push_str(&format!(" {v:+.1}m/s"));
    }
    if let Some(v) = num("heading_deg") {
        s.push_str(&format!(" {v:.0}°"));
    }
    if let Some(v) = num("temperature_c") {
        s.push_str(&format!(" {v:.1}C"));
    }
    if let (Some(h), Some(v)) = (num("wind_heading_deg"), num("wind_speed_kmh")) {
        s.push_str(&format!(" wind {h:.0}°/{v:.1} km/h"));
        if let Some(g) = num("wind_gust_kmh") {
            s.push_str(&format!(" gust {g:.0}"));
        }
    }
    if let Some(v) = num("humidity_pct") {
        s.push_str(&format!(" {v:.0}%"));
    }
    if let Some(v) = num("pressure_hpa") {
        s.push_str(&format!(" {v:.1}hPa"));
    }
    if let Some(n) = st("name").or_else(|| st("device_type")) {
        s.push_str(&format!(" {n}"));
    }
    if let Some(t) = st("text") {
        s.push_str(&format!(" \"{}\"", t.replace('\n', "·")));
    }
    if d.get("distress").is_some() {
        s.push_str(" DISTRESS");
    }
    if let Some(e) = st("error") {
        s.push_str(&format!(" [{e}]"));
    }
    if let Some(snr) = d.get("lora").and_then(|l| l.get("snr_db")).and_then(|v| v.as_f64()) {
        s.push_str(&format!(" snr={snr:.1}dB"));
    }
    s
}

fn mesh_summary(proto: &str, kind: &str, d: &serde_json::Value) -> String {
    let st = |k: &str| d.get(k).and_then(|v| v.as_str());
    let mut s = format!("{proto} {kind}");
    if let Some(from) = st("from") {
        s.push_str(&format!(" {from} > {}", st("to").unwrap_or("?")));
    }
    if let Some(n) = st("sender").or_else(|| st("name")).or_else(|| st("long_name")) {
        s.push_str(&format!(" {n}"));
    }
    if let Some(t) = st("node_type") {
        s.push_str(&format!(" ({t})"));
    }
    if let (Some(src), Some(dst)) = (st("src_hash"), st("dest_hash")) {
        s.push_str(&format!(" {src} > {dst}"));
    }
    if let Some(c) = st("channel") {
        s.push_str(&format!(" [{c}]"));
    }
    if let (Some(lat), Some(lon)) = (d.get("lat").and_then(|v| v.as_f64()), d.get("lon").and_then(|v| v.as_f64())) {
        s.push_str(&format!(" pos={lat:.5},{lon:.5}"));
    }
    if let Some(dm) = d.get("telemetry").and_then(|t| t.get("device_metrics")) {
        if let Some(b) = dm.get("battery_level") {
            s.push_str(&format!(" batt={b}%"));
        }
        if let Some(v) = dm.get("voltage").and_then(|v| v.as_f64()) {
            s.push_str(&format!(" {v:.2}V"));
        }
    }
    if let Some(h) = d.get("hops_away").or_else(|| d.get("hops")) {
        s.push_str(&format!(" hops={h}"));
    }
    if let Some(t) = st("text") {
        s.push_str(&format!(" \"{}\"", t.replace('\n', "·")));
    }
    if let Some(snr) = d.get("lora").and_then(|l| l.get("snr_db")).and_then(|v| v.as_f64()) {
        s.push_str(&format!(" snr={snr:.1}dB"));
    }
    s
}

/// Consume the bus until it closes, printing each message to stdout.
pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, fmt: ConsoleFormat) {
    loop {
        match rx.recv().await {
            Ok(msg) => println!("{}", format_message(&msg, fmt)),
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("console output lagged, dropped {n} messages");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xng_types::{AppInfo, Mode, Provenance, StationIdentity};

    fn line(kind: &'static str, details: serde_json::Value) -> String {
        let m = Message {
            mode: Mode::Iridium,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_626_000_000,
            signal: Default::default(),
            decode: Default::default(),
            body: MessageBody::Iridium { kind: kind.into(), details },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        };
        format_message(&m, ConsoleFormat::Pretty)
    }

    #[test]
    fn broadcast_shows_sat_beam_slot_time_assignments() {
        let s = line(
            "broadcast",
            json!({
                "bc_type": 0, "sat": 12, "beam": 34, "slot": 1,
                "info_type": 1, "iri_time_unix": 1_700_000_000.0,
                "assignments": [{"access":1},{"access":2},{"access":3}],
            }),
        );
        assert!(s.contains("IRIDIUM broadcast"), "{s}");
        assert!(s.contains("sat=12") && s.contains("beam=34"), "{s}");
        assert!(s.contains("slot=1"), "{s}");
        assert!(s.contains("time="), "{s}");
        assert!(s.contains("asn=3"), "{s}");
    }

    #[test]
    fn ip_data_iip_shows_frame_type_seq_ack_ascii_and_lcw() {
        let s = line(
            "ip-data",
            json!({
                "ip_frame": "IIP", "ip_type": "data", "seq": 7, "ack": 99,
                "data_ascii": "HELLO",
                "lcw": {"type": "maint", "code": "geoloc"},
            }),
        );
        assert!(s.contains("IRIDIUM ip-data IIP data"), "{s}");
        assert!(s.contains("seq=7") && s.contains("ack=99"), "{s}");
        assert!(s.contains("| HELLO"), "{s}");
        assert!(s.contains("lcw=maint:geoloc"), "{s}");
    }

    #[test]
    fn ip_data_iiq_shows_counter() {
        let s = line("ip-data", json!({ "ip_frame": "IIQ", "flags": 5, "counter": 291 }));
        assert!(s.contains("IRIDIUM ip-data IIQ"), "{s}");
        assert!(s.contains("ctr=291"), "{s}");
    }

    #[test]
    fn msg_ascii_shows_group_ric_seq_text_and_multipart() {
        let s = line(
            "msg",
            json!({
                "block": 3, "frame": 9, "group": "1",
                "body": { "ric": 1234567, "format": 5, "seq": 7, "content": "ascii",
                          "text": "CALL OPS", "ctr": 0, "ctr_max": 1, "csum_ok": true },
            }),
        );
        assert!(s.contains("IRIDIUM msg"), "{s}");
        assert!(s.contains("grp=1"), "{s}");
        assert!(s.contains("ric=1234567"), "{s}");
        assert!(s.contains("seq=7"), "{s}");
        assert!(s.contains("| CALL OPS"), "{s}");
        assert!(s.contains("[1/2]"), "{s}");
    }

    #[test]
    fn msg_bcd_shows_digits() {
        let s = line(
            "msg",
            json!({
                "block": 1, "frame": 2, "group": "0",
                "body": { "ric": 42, "format": 3, "seq": 1, "content": "bcd", "digits": "4155550100" },
            }),
        );
        assert!(s.contains("| 4155550100"), "{s}");
    }

    #[test]
    fn voice_voc_shows_type_and_lcw_nested_code() {
        let s = line(
            "voice",
            json!({
                "voice_type": "VOC", "ambe_hex": "deadbeef",
                "lcw": {"type": "hndof", "code": {"code": "handoff_resp"}},
            }),
        );
        assert!(s.contains("IRIDIUM voice VOC"), "{s}");
        assert!(s.contains("lcw=hndof:handoff_resp"), "{s}");
    }

    #[test]
    fn voice_silent_lcw_is_omitted() {
        let s = line(
            "voice",
            json!({ "voice_type": "VOC", "lcw": {"type": "maint", "code": "<silent>"} }),
        );
        assert!(s.contains("IRIDIUM voice VOC"), "{s}");
        assert!(!s.contains("lcw="), "silent lcw should be omitted: {s}");
    }

    #[test]
    fn gate_summary_names_flight_route_and_gate() {
        let s = app_summary(&json!({
            "app": "gate", "kind": "gate_assign", "gate": "43", "gate_status": "OPEN",
            "flight_number": "UA0942", "departure": "KIAD", "arrival": "LPPT",
        }));
        assert_eq!(s.as_deref(), Some("GATE ASSIGN UA0942 KIAD->LPPT gate 43"));
        let s = app_summary(&json!({"app": "gate", "kind": "arrival_gate", "gate": "4", "arrival": "BFL"}));
        assert_eq!(s.as_deref(), Some("ARRIVAL GATE BFL gate 4"));
        let s = app_summary(&json!({
            "app": "gate", "kind": "departure_gate", "format": "PDC", "gate": "12",
            "flight_number": "JZA110", "departure": "CYWG", "arrival": "CYOW",
        }));
        assert_eq!(s.as_deref(), Some("DEPARTURE GATE JZA110 CYWG->CYOW gate 12"));
        let s = app_summary(&json!({"app": "gate", "kind": "arrival_gate", "format": "JETBLUE_INR", "gate": "514"}));
        assert_eq!(s.as_deref(), Some("ARRIVAL GATE gate 514"));
        let s = app_summary(&json!({
            "app": "gate", "kind": "arrival_gate", "format": "JAZZ_FLIGHT_DATA", "gate": "A17",
            "departure": "YVR", "departure_gate": "C40", "arrival": "YYC",
        }));
        assert_eq!(s.as_deref(), Some("ARRIVAL GATE YVR->YYC dep gate C40 gate A17"));
    }

    #[test]
    fn media_advisory_summary_names_links() {
        let app = serde_json::to_value(xng_acars::AcarsApp::MediaAdvisory(
            xng_acars::media_adv::parse("0LS090353V/").unwrap(),
        ))
        .unwrap();
        assert_eq!(
            app_summary(&app).as_deref(),
            Some("MEDIA-ADV Default SATCOM lost at 09:03:53, VHF ACARS available")
        );
        let s = app_summary(&json!({
            "app": "media_advisory", "established": true, "current_link": "H",
            "current_link_name": "HF", "time": "03:36:24", "available": [], "available_names": [],
        }));
        assert_eq!(s.as_deref(), Some("MEDIA-ADV HF established at 03:36:24, no link available"));
    }
}
