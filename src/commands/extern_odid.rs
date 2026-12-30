//! `xng extern --format odid`: Open Drone ID frames from a receiver xng does
//! not drive itself (an ESP32 or nRF sniffer on a serial port, a Wi-Fi
//! monitor script, a replayed capture), one frame per line.
//!
//! A line is either whitespace-separated tokens or a JSON object. The only
//! required part is the payload in hex: the bytes after the transport's
//! message counter, i.e. one 25-byte message or a message pack.
//!
//! ```text
//! wifi_beacon 208 f0190500004d4647...            transport, counter, payload
//! bt_legacy mac=aa:bb:cc:dd:ee:ff rssi=-71 0212...
//! {"transport":"wifi_nan","mac":"aa:bb:cc:dd:ee:ff","counter":3,"rssi":-60,"freq":2437000000,"hex":"f019..."}
//! ```
//!
//! Lines starting with `#` are comments.

use chrono::{TimeZone, Utc};
use serde_json::Value;
use xng_odid::{Frame, Tracker, Transport};
use xng_types::{AppInfo, Message, Mode, Provenance, StationIdentity};

#[derive(Default)]
struct Line {
    transport: Transport,
    mac: Option<[u8; 6]>,
    counter: Option<u8>,
    rssi: Option<f32>,
    freq: u64,
    time: Option<f64>,
    payload: Option<Vec<u8>>,
}

fn transport(s: &str) -> Option<Transport> {
    Some(match s.to_ascii_lowercase().replace('-', "_").as_str() {
        "bt_legacy" | "bt4" | "ble" | "bluetooth" => Transport::BtLegacy,
        "bt_long_range" | "bt5" | "bt5_lr" | "ble_lr" => Transport::BtLongRange,
        "wifi_nan" | "nan" => Transport::WifiNan,
        "wifi_beacon" | "beacon" | "wifi" => Transport::WifiBeacon,
        _ => return None,
    })
}

pub(super) fn unhex(s: &str) -> Option<Vec<u8>> {
    let s: String = s.chars().filter(|c| !matches!(c, ':' | '-')).collect();
    if s.len() % 2 != 0 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn mac(s: &str) -> Option<[u8; 6]> {
    unhex(s)?.try_into().ok()
}

impl Line {
    fn set(&mut self, key: &str, val: &str) {
        match key {
            "transport" => self.transport = transport(val).unwrap_or_default(),
            "mac" | "sender" | "addr" | "address" => self.mac = mac(val),
            "counter" | "ctr" => self.counter = val.parse().ok(),
            "rssi" => self.rssi = val.parse().ok(),
            "freq" | "frequency" | "frequency_hz" => self.freq = val.parse::<f64>().map(|f| f as u64).unwrap_or(0),
            "t" | "time" | "timestamp" => self.time = val.parse().ok(),
            "hex" | "payload" | "data" => self.payload = unhex(val),
            _ => {}
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut out = Line::default();
        if line.starts_with('{') {
            let v: Value = serde_json::from_str(line).ok()?;
            for (k, val) in v.as_object()? {
                let text = val.as_str().map(str::to_string).unwrap_or_else(|| val.to_string());
                out.set(k, &text);
            }
        } else {
            for tok in line.split_whitespace() {
                if let Some((k, v)) = tok.split_once('=') {
                    out.set(&k.to_ascii_lowercase(), v);
                } else if let Some(t) = transport(tok) {
                    out.transport = t;
                } else if tok.len() >= 2 * xng_odid::MESSAGE_LEN {
                    out.payload = unhex(tok);
                } else if tok.contains(':') {
                    out.mac = mac(tok);
                } else if let Ok(n) = tok.parse() {
                    out.counter = Some(n);
                }
            }
        }
        out.payload.is_some().then_some(out)
    }
}

/// One input session: the lines of one receiver or one replay, and the
/// tracker that lets later frames of a sender carry its ID. State never
/// outlives the session, so a new capture starts clean.
#[derive(Default)]
pub struct Input {
    tracker: Tracker,
}

impl Input {
    /// Parse one line into a normalized drone message.
    pub fn parse_line(&mut self, line: &str, station: &StationIdentity) -> Option<Message> {
        let l = Line::parse(line)?;
        let raw = l.payload?;
        let frame = match Frame::parse(l.transport, l.mac, l.counter, &raw) {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!("odid: {e}");
                return None;
            }
        };
        let timestamp = l
            .time
            .and_then(|t| Utc.timestamp_opt(t as i64, (t.fract() * 1e9) as u32).single())
            .unwrap_or_else(Utc::now);
        let state = self.tracker.update(&frame, timestamp);
        let source = Provenance { station: station.clone(), app: AppInfo::xng(), sdr: None, channel: None };
        Some(xng_odid::to_message(Mode::Extern, &frame, &state, timestamp, l.freq, l.rssi, Some(raw), source))
    }
}

/// Parse one line on its own, with no memory of earlier lines.
pub fn parse_line(line: &str, station: &StationIdentity) -> Option<Message> {
    Input::default().parse_line(line, station)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::MessageBody;

    const PACK: &str = "f0190500004d464731413031323334353637383900000000000050f610005c527ebcba251ba88cb4b60000aa099808394100000a00300052656372656174696f6e616c00000000000000000000004004a485251b6edbb3b601003200000000150000000000000050004742522d4f502d31323341424344000000000000000000";

    #[test]
    fn token_and_json_lines_agree() {
        let st = StationIdentity::new("T");
        let a = parse_line(&format!("wifi_beacon 208 mac=aa:bb:cc:00:00:01 rssi=-71 freq=2437000000 t=1765195200.5 {PACK}"), &st).unwrap();
        let b = parse_line(
            &format!(r#"{{"transport":"wifi-beacon","mac":"aa:bb:cc:00:00:01","counter":208,"rssi":-71,"freq":2437000000,"t":1765195200.5,"hex":"{PACK}"}}"#),
            &st,
        )
        .unwrap();
        for m in [&a, &b] {
            assert_eq!(m.mode, Mode::Extern);
            assert_eq!(m.frequency_hz, 2_437_000_000);
            assert_eq!(m.signal.rssi_db, Some(-71.0));
            assert_eq!(m.timestamp.timestamp_millis(), 1_765_195_200_500);
            assert_eq!(m.raw.as_ref().map(Vec::len), Some(128));
            let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!() };
            assert_eq!((protocol.as_str(), kind.as_str()), ("open_drone_id", "pack"));
            assert_eq!(details["id"], "MFG1A0123456789");
            assert_eq!(details["sender"], "aa:bb:cc:00:00:01");
            assert_eq!(details["counter"], 208);
            assert_eq!(details["operator"]["id"], "GBR-OP-123ABCD");
        }
        assert_eq!(a.body, b.body);
    }

    #[test]
    fn a_session_remembers_its_senders_and_a_new_one_does_not() {
        let st = StationIdentity::new("T");
        let basic = format!("0212{}", "41".repeat(4) + "3141" + &"00".repeat(17));
        let self_id = format!("3200{}", "00".repeat(23));
        let id = |m: Message| match m.body {
            MessageBody::Drone { details, .. } => details["id"].as_str().unwrap().to_string(),
            _ => unreachable!(),
        };
        let mut session = Input::default();
        session.parse_line(&format!("bt_legacy mac=aa:bb:cc:00:00:09 {basic}"), &st).unwrap();
        let later = session.parse_line(&format!("bt_legacy mac=aa:bb:cc:00:00:09 {self_id}"), &st).unwrap();
        assert_eq!(id(later), "AAAA1A");
        let fresh = Input::default().parse_line(&format!("bt_legacy mac=aa:bb:cc:00:00:09 {self_id}"), &st).unwrap();
        assert_eq!(id(fresh), "aa:bb:cc:00:00:09");
    }

    #[test]
    fn ignores_comments_and_junk() {
        let st = StationIdentity::new("T");
        assert!(parse_line("# comment", &st).is_none());
        assert!(parse_line("", &st).is_none());
        assert!(parse_line("wifi_beacon 1 zz", &st).is_none());
        assert!(parse_line(&format!("bt_legacy {}", "72".repeat(25)), &st).is_none());
    }
}
