//! UAT (978 MHz) output as dump978-fa serves it, for the feeders that read
//! dump978: readsb's `uat_in`, PiAware and skyaware978 (raw messages,
//! dump978's port 30978) and rbfeeder (decoded JSON, port 30979).
//!
//! Raw lines are `-<hex>;` for a downlink (aircraft) and `+<hex>;` for an
//! uplink (FIS-B), over the error-corrected payload without parity, then
//! `rs=<symbols corrected>;rssi=<dBFS>;t=<unix seconds>;`. A new raw client
//! first gets one `!key=value;` line naming the program. JSON is one object
//! per downlink; dump978 sends no uplinks there and neither does this.
//! The formats follow dump978's `uat_message.cc` and `socket_output.cc`.

use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use xng_mode_uat::{fec, UatDownlink};
use xng_types::{Message, Mode};

/// Which of dump978's two ports to imitate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Raw,
    Json,
}

/// The line a raw client gets first. `fecfix` tells PiAware that the sender's
/// error correction doesn't have the bug of the first dump978.
fn header() -> String {
    format!("!fecfix=1;program=xng;version={};\n", env!("CARGO_PKG_VERSION"))
}

/// One raw line. `None` for anything but a received UAT frame.
pub fn format_raw(msg: &Message) -> Option<String> {
    let payload = payload(msg)?;
    let mut line = String::with_capacity(2 * payload.len() + 48);
    line.push(if payload.len() == fec::UPLINK_DATA_BYTES { '+' } else { '-' });
    for b in &payload {
        line.push_str(&format!("{b:02x}"));
    }
    line.push(';');
    if let Some(n) = msg.decode.fec_corrected.filter(|n| *n > 0) {
        line.push_str(&format!("rs={n};"));
    }
    if let Some(db) = msg.signal.rssi_db {
        line.push_str(&format!("rssi={db:.1};"));
    }
    line.push_str(&format!("t={};\n", msg.timestamp.format("%s%.3f")));
    Some(line)
}

/// One JSON line. `None` for uplinks and anything that isn't UAT.
pub fn format_json(msg: &Message) -> Option<String> {
    let payload = payload(msg).filter(|p| p.len() != fec::UPLINK_DATA_BYTES)?;
    let mut o = UatDownlink::decode(&payload).ok()?.to_json();
    let fields = o.as_object_mut()?;
    fields.remove("payload_type"); // xng's own
    let rssi = msg.signal.rssi_db.map_or(0.0, |db| (f64::from(db) * 10.0).round() / 10.0);
    fields.insert(
        "metadata".into(),
        serde_json::json!({
            "rssi": rssi,
            "errors": msg.decode.fec_corrected.unwrap_or(0),
            "received_at": msg.timestamp.timestamp_millis() as f64 / 1000.0,
        }),
    );
    Some(format!("{o}\n"))
}

fn payload(msg: &Message) -> Option<Vec<u8>> {
    if msg.mode != Mode::Uat {
        return None;
    }
    fec::strip_parity(msg.raw.as_deref()?)
}

/// Serve UAT frames on `addr` (e.g. `0.0.0.0:30978`).
pub async fn run(rx: broadcast::Receiver<Arc<Message>>, addr: String, format: Format) -> std::io::Result<()> {
    serve(rx, TcpListener::bind(&addr).await?, format).await
}

async fn serve(mut rx: broadcast::Receiver<Arc<Message>>, listener: TcpListener, format: Format) -> std::io::Result<()> {
    let name = match format {
        Format::Raw => "UAT raw",
        Format::Json => "UAT JSON",
    };
    tracing::info!("{name} output on {}", listener.local_addr()?);
    let mut clients = tokio::task::JoinSet::new();
    loop {
        let (mut sock, peer) = tokio::select! {
            client = listener.accept() => client?,
            // Messages here only tell when decoding has ended.
            msg = rx.recv() => match msg {
                Err(broadcast::error::RecvError::Closed) => break,
                _ => continue,
            },
        };
        while clients.try_join_next().is_some() {}
        tracing::info!("{name} client connected: {peer}");
        let mut rx = rx.resubscribe();
        clients.spawn(async move {
            if format == Format::Raw && sock.write_all(header().as_bytes()).await.is_err() {
                return;
            }
            let mut unread = [0u8; 256];
            loop {
                let received = tokio::select! {
                    msg = rx.recv() => msg,
                    // Clients send nothing; this notices one that has left.
                    n = sock.read(&mut unread) => match n {
                        Ok(0) | Err(_) => break,
                        Ok(_) => continue,
                    },
                };
                let line = match received {
                    Ok(msg) => match format {
                        Format::Raw => format_raw(&msg),
                        Format::Json => format_json(&msg),
                    },
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                if let Some(line) = line {
                    if sock.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        });
    }
    // Let connected clients have what is left, but don't wait on a stuck one.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{AppInfo, Provenance, StationIdentity};

    const FRAMES: &str = include_str!("../../crates/xng-mode-uat/tests/data/uat_frames.txt");

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// A frame as the decoder publishes it, from its corrected payload.
    fn msg(payload: &[u8], errors: usize) -> Message {
        let wire = fec::encode_frame(payload).unwrap();
        let (message, _) = xng_mode_uat::decode_frame(&wire).unwrap();
        let frame = xng_mode_uat::UatFrame {
            message,
            errors,
            wire_bytes: wire,
            payload: payload.to_vec(),
            level_dbfs: -12.34,
        };
        let source = Provenance { station: StationIdentity::new("T"), app: AppInfo::xng(), sdr: None, channel: None };
        let mut m = xng_mode_uat::to_message(&frame, 978_000_000, source);
        m.timestamp = chrono::DateTime::from_timestamp_millis(1_420_000_000_007).unwrap();
        m
    }

    #[test]
    fn real_frames_come_out_as_dump978_wrote_them() {
        let (mut kinds, mut positions) = ((0, 0), 0);
        for line in FRAMES.lines().filter(|l| !l.is_empty()) {
            let hex = &line[1..line.find(';').unwrap()];
            let m = msg(&unhex(hex), 0);
            assert_eq!(format_raw(&m).unwrap(), format!("{}{hex};rssi=-12.3;t=1420000000.007;\n", &line[..1]));
            match &line[..1] {
                "-" => {
                    kinds.0 += 1;
                    let v: serde_json::Value = serde_json::from_str(&format_json(&m).unwrap()).unwrap();
                    assert_eq!(v["address"].as_str().unwrap(), &hex[2..8]);
                    assert_eq!(v["metadata"], serde_json::json!({"rssi": -12.3, "errors": 0, "received_at": 1_420_000_000.007}));
                    assert!(v.get("payload_type").is_none());
                    // The same frame keeps its position on the map and on SBS and Beast.
                    let fix = crate::outputs::aircraft::aircraft_fix(&m).unwrap();
                    assert_eq!(fix.lat, v["position"]["lat"].as_f64());
                    positions += usize::from(fix.lat.is_some());
                }
                _ => {
                    kinds.1 += 1;
                    assert!(format_json(&m).is_none(), "no uplinks in the JSON output");
                }
            }
        }
        assert_eq!(kinds, (30, 21));
        assert!(positions > 0);
    }

    #[test]
    fn a_frame_received_with_errors_goes_out_corrected() {
        let payload = unhex("00a66ef135445d525a0c0519119021204800");
        let mut m = msg(&payload, 2);
        assert_eq!(
            format_raw(&m).unwrap(),
            "-00a66ef135445d525a0c0519119021204800;rs=2;rssi=-12.3;t=1420000000.007;\n"
        );
        m.mode = Mode::Adsb;
        assert!(format_raw(&m).is_none() && format_json(&m).is_none());
    }

    #[tokio::test]
    async fn raw_clients_get_the_header_then_frames() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let (tx, rx) = broadcast::channel(8);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve(rx, listener, Format::Raw));
        let mut lines = BufReader::new(tokio::net::TcpStream::connect(addr).await.unwrap()).lines();
        let first = lines.next_line().await.unwrap().unwrap();
        assert!(first.starts_with("!fecfix=1;program=xng;version="), "{first}");
        while tx.receiver_count() < 2 {
            tokio::task::yield_now().await; // the client's subscription
        }
        tx.send(Arc::new(msg(&unhex("00a66ef135445d525a0c0519119021204800"), 0))).unwrap();
        let next = lines.next_line().await.unwrap().unwrap();
        assert!(next.starts_with("-00a66ef135445d525a0c0519119021204800;"), "{next}");

        // A client that leaves is let go without waiting for the next frame.
        let gone = tokio::net::TcpStream::connect(addr).await.unwrap();
        let wait = |n: usize| {
            let tx = tx.clone();
            async move {
                while tx.receiver_count() != n {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
        };
        let limit = std::time::Duration::from_secs(5);
        tokio::time::timeout(limit, wait(3)).await.unwrap();
        drop(gone);
        tokio::time::timeout(limit, wait(2)).await.unwrap();

        // The end of decoding ends the server, after the last frame is out.
        tx.send(Arc::new(msg(&unhex("00a66ef135445d525a0c0519119021204800"), 0))).unwrap();
        drop(tx);
        assert!(lines.next_line().await.unwrap().unwrap().starts_with("-00a66e"));
        assert!(lines.next_line().await.unwrap().is_none());
        tokio::time::timeout(limit, server).await.unwrap().unwrap().unwrap();
    }
}
