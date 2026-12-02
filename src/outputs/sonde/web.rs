//! Dashboard endpoints for sondes (the page itself is `/sondes`):
//!
//! - `GET /api/sondes[?days=N]`: flights (live first, then history; `days`
//!   limits history, default 30, 0 = all)
//! - `GET /api/sondes/<id or serial>[?points=N]`: one flight with its track
//!   (thinned to `points`, default 3000, 0 = all)
//! - `GET /api/sondes/<id or serial>/skewt`: the sounding for a Skew-T
//! - `GET /api/sondes/<id or serial>/export.kml` / `export.csv`

use chrono::Utc;

/// The radiosonde page (`/sondes`): live flights, history, predictions,
/// Skew-T and exports.
pub const PAGE: &str = include_str!("../assets/sondes.html");
use serde_json::json;

use super::{export, tracker_lock};

/// A response: status, content type, body, extra headers.
pub struct Reply {
    pub status: u16,
    pub ctype: &'static str,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl Reply {
    fn json(status: u16, body: String) -> Self {
        Self { status, ctype: "application/json", body, headers: Vec::new() }
    }
}

fn query(path: &str, key: &str) -> Option<u64> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.parse().ok()).flatten()
    })
}

fn decode(s: &str) -> String {
    // Serials are plain ASCII; only %XX escapes need undoing.
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Answer a `/api/sondes...` request.
pub fn route(path: &str) -> Reply {
    let now = Utc::now();
    let base = path.split('?').next().unwrap_or(path);
    let rest = base.trim_start_matches("/api/sondes").trim_matches('/');
    if rest.is_empty() {
        let days = query(path, "days").unwrap_or(30) as u32;
        return Reply::json(200, tracker_lock().list(now, days).to_string());
    }
    let (key, action) = match rest.split_once('/') {
        Some((k, a)) => (decode(k), a),
        None => (decode(rest), ""),
    };
    let flight = {
        let t = tracker_lock();
        t.find(&key).map(|f| (f, t.station()))
    };
    let Some((f, station)) = flight else {
        return Reply::json(404, json!({"error": "no such flight"}).to_string());
    };
    let file = |ext: &str| format!("attachment; filename=\"{}.{ext}\"", f.id);
    match action {
        "" => Reply::json(200, f.detail(now, station, query(path, "points").unwrap_or(3000) as usize).to_string()),
        "skewt" => Reply::json(200, export::sounding(&f).to_string()),
        "export.kml" => Reply {
            status: 200,
            ctype: "application/vnd.google-earth.kml+xml",
            body: export::kml(&f),
            headers: vec![("Content-Disposition".into(), file("kml"))],
        },
        "export.csv" => Reply {
            status: 200,
            ctype: "text/csv; charset=utf-8",
            body: export::csv(&f),
            headers: vec![("Content-Disposition".into(), file("csv"))],
        },
        _ => Reply::json(404, json!({"error": "unknown sonde endpoint"}).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_and_escapes() {
        assert_eq!(query("/api/sondes?days=7", "days"), Some(7));
        assert_eq!(query("/api/sondes", "days"), None);
        assert_eq!(decode("S%31234"), "S1234");
        assert_eq!(decode("100%"), "100%");
    }

    #[test]
    fn unknown_flight_is_404() {
        let r = route("/api/sondes/NOPE-NOT-HERE/skewt");
        assert_eq!(r.status, 404);
        let r = route("/api/sondes?days=1");
        assert_eq!(r.status, 200);
        assert!(r.body.contains("\"flights\""));
    }
}
