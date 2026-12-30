//! SBS-1 ("BaseStation") output: the CSV line protocol dump1090/readsb
//! serve on TCP 30003, consumed by Virtual Radar Server, PlanePlotter,
//! and most ADS-B aggregator feeders. We serve it the same way: listen,
//! and stream MSG lines to every connected client.

use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use xng_types::{Message, Mode};

use super::aircraft::aircraft_fix;

/// Render a message as an SBS-1 ("BaseStation") MSG line. Any body that yields
/// an [`AircraftFix`](super::aircraft::AircraftFix) (Mode S / UAT / HFDL) maps;
/// everything else returns None.
pub fn format_sbs(msg: &Message) -> Option<String> {
    let f = aircraft_fix(msg)?;
    let icao = &f.icao;
    // Transmission type: 1 ident, 3 airborne position, 4 velocity,
    // 5 surveillance altitude, 6 squawk.
    let tt = if f.lat.is_some() {
        3
    } else if f.speed_kt.is_some() && !f.speed_is_airspeed {
        4
    } else if f.callsign.is_some() {
        1
    } else if f.squawk.is_some() {
        6
    } else if f.altitude_ft.is_some() {
        5
    } else {
        return None;
    };
    let d = msg.timestamp.format("%Y/%m/%d");
    let t = msg.timestamp.format("%H:%M:%S%.3f");
    let fmt_f = |v: Option<f64>, p: usize| v.map(|x| format!("{x:.p$}")).unwrap_or_default();
    let fmt_i = |v: Option<i32>| v.map(|x| x.to_string()).unwrap_or_default();
    Some(format!(
        "MSG,{tt},1,1,{icao},1,{d},{t},{d},{t},{},{},{},{},{},{},{},{},,,,",
        f.callsign.as_deref().unwrap_or(""),
        fmt_i(f.altitude_ft),
        fmt_f(f.speed_kt, 1),
        fmt_f(f.track_deg, 1),
        fmt_f(f.lat, 5),
        fmt_f(f.lon, 5),
        fmt_i(f.vertical_rate_fpm),
        f.squawk.as_deref().unwrap_or(""),
    ))
}

/// Serve SBS lines on `addr` (e.g. `0.0.0.0:30003`).
pub async fn run(rx: broadcast::Receiver<Arc<Message>>, addr: String, mode_s_only: bool) -> std::io::Result<()> {
    let listener = TcpListener::bind(&addr).await?;
    tracing::info!("SBS (BaseStation) output on {addr}");
    loop {
        let (mut sock, peer) = listener.accept().await?;
        tracing::info!("SBS client connected: {peer}");
        let mut rx = rx.resubscribe();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    // Positions converted from other modes stay off a
                    // feed that is forwarded as received 1090 MHz traffic.
                    Ok(msg) if mode_s_only && msg.mode != Mode::Adsb => continue,
                    Ok(msg) => {
                        if let Some(line) = format_sbs(&msg) {
                            if sock.write_all(format!("{line}\r\n").as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{DecodeQuality, MessageBody, Provenance, SignalQuality, StationIdentity};

    #[test]
    fn position_message_renders_msg3() {
        let msg = Message {
            mode: Mode::Adsb,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_090_000_000,
            signal: SignalQuality::default(),
            decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body: MessageBody::ModeS {
                df: 17,
                icao: Some("40621D".into()),
                callsign: None,
                altitude_ft: Some(38_000),
                squawk: None,
                lat: Some(52.2572),
                lon: Some(3.91937),
                speed_kt: None,
                speed_type: None,
                track_deg: None,
                vertical_rate_fpm: None,
                comm_b: None,
                adsb_status: None,
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        };
        let line = format_sbs(&msg).unwrap();
        assert!(line.starts_with("MSG,3,1,1,40621D,1,"), "{line}");
        assert!(line.contains(",38000,"), "{line}");
        assert!(line.contains(",52.25720,3.91937,"), "{line}");
    }

    fn msg_with(mode: Mode, body: MessageBody) -> Message {
        Message {
            mode,
            timestamp: chrono::Utc::now(),
            frequency_hz: 0,
            signal: SignalQuality::default(),
            decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body,
            raw: None,
            source: Provenance {
                station: StationIdentity::new("T"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    fn acars(app: serde_json::Value) -> Message {
        msg_with(
            Mode::Iridium,
            MessageBody::Acars(xng_types::AcarsCore {
                mode: '2',
                tail: Some("N123AB".into()),
                label: "B6".into(),
                sublabel: None,
                mfi: None,
                block_id: Some('4'),
                ack: None,
                flight: Some("AS0123".into()),
                msg_num: None,
                text: String::new(),
                more_to_come: false,
                reassembled: false,
                assstat: None,
                app: Some(app),
                link: None,
            }),
        )
    }

    // An ADS-C basic report carried over ACARS (here Iridium SBD) renders an
    // SBS position line keyed on the airframe-id ICAO; projected positions
    // are not the aircraft's and are ignored. Beast does not carry it.
    #[test]
    fn adsc_report_over_acars_renders_sbs() {
        let m = acars(serde_json::json!({
            "app": "adsc",
            "tags": [
                {"tag": "fixed_projection", "lat": 10.0, "lon": 10.0, "alt_ft": 1000, "eta_s": 60},
                {"tag": "report", "kind": "periodic", "lat": 51.61, "lon": -30.25, "alt_ft": 37000},
                {"tag": "earth_ref", "true_track_valid": true, "true_track_deg": 271.4, "ground_speed_kt": 486.0, "vert_speed_fpm": 0},
                {"tag": "flight_id", "id": "ASA123"},
                {"tag": "airframe_id", "icao": "a1b2c3"}
            ]
        }));
        let line = format_sbs(&m).unwrap();
        assert!(line.starts_with("MSG,3,1,1,A1B2C3,1,"), "{line}");
        assert!(line.contains(",ASA123,37000,486.0,271.4,51.61000,-30.25000,0,"), "{line}");
        assert!(crate::outputs::beast::format_beast(&m).is_empty());
    }

    // A free-text position with no ICAO (no airframe-id, no aircraft database
    // match for the tail) has no SBS line: SBS needs an address.
    #[test]
    fn acars_position_without_icao_has_no_sbs_line() {
        let m = acars(serde_json::json!({"position": {"latitude": 43.52, "longitude": -123.29}}));
        assert!(format_sbs(&m).is_none());
    }

    // XM-2.2: a UAT 978 ADS-B state vector renders an SBS position line keyed
    // on the same ICAO hex Mode S uses, so 978 traffic reaches tar1090/VRS.
    #[test]
    fn uat_position_renders_sbs() {
        let body = MessageBody::Uat {
            kind: "adsb".into(),
            details: serde_json::json!({
                "address": "a1b2c3", "callsign": "N12345",
                "geometric_altitude": 9500, "ground_speed": 142.0,
                "true_track": 271.0, "lat": 37.6189, "lon": -122.3750,
            }),
        };
        let line = format_sbs(&msg_with(Mode::Uat, body)).unwrap();
        assert!(line.starts_with("MSG,3,1,1,A1B2C3,1,"), "{line}");
        assert!(line.contains(",N12345,"), "{line}");
        assert!(line.contains(",9500,"), "{line}");
        assert!(line.contains(",37.61890,-122.37500,"), "{line}");
    }

    // XM-2.2: an HFDL position HFNPDU (ICAO from the logon cache) renders too.
    #[test]
    fn hfdl_position_renders_sbs() {
        let body = MessageBody::Hfdl {
            kind: "hfnpdu".into(),
            details: serde_json::json!({
                "icao": "ABCDEF",
                "position": { "lat": 51.5, "lon": -0.12, "flight": "BAW123", "icao": "ABCDEF" },
            }),
        };
        let line = format_sbs(&msg_with(Mode::Hfdl, body)).unwrap();
        assert!(line.starts_with("MSG,3,1,1,ABCDEF,1,"), "{line}");
        assert!(line.contains(",BAW123,"), "{line}");
        assert!(line.contains(",51.50000,-0.12000,"), "{line}");
    }

    // A non-position body (or one without an ICAO) yields no SBS line.
    #[test]
    fn non_aircraft_body_has_no_sbs_line() {
        let body = MessageBody::Hfdl { kind: "logon".into(), details: serde_json::json!({ "who": {} }) };
        assert!(format_sbs(&msg_with(Mode::Hfdl, body)).is_none());
    }
}
