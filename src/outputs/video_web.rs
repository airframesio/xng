//! The dashboard's analog video pages: `/video` (live pictures and signal
//! details of every tuned video carrier), `/api/video` (state as JSON),
//! `/video/stream?f=<Hz>` (the live picture as an MJPEG stream, which any
//! browser shows in an `<img>`), and `/video/frame.jpg?f=<Hz>` (the latest
//! picture).

use crate::video::hub;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast::error::RecvError;

pub const PAGE: &str = include_str!("assets/video.html");

const BOUNDARY: &str = "xngvideoframe";

fn query<'a>(path: &'a str, key: &str) -> Option<&'a str> {
    path.split_once('?')?.1.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then_some(v)
    })
}

/// The carrier a request names with `?f=`: Hz, or the only one there is.
fn carrier(path: &str) -> Option<u64> {
    let known = hub().frequencies();
    match query(path, "f") {
        Some(v) => {
            let hz = v.parse::<u64>().ok().or_else(|| crate::freq::parse_hz(v).ok())?;
            known.contains(&hz).then_some(hz)
        }
        None => (known.len() == 1).then(|| known[0]),
    }
}

/// Everything the page draws.
pub fn state_json() -> String {
    hub().state().to_string()
}

async fn plain(sock: &mut tokio::net::TcpStream, status: &str, body: &str) {
    let _ = sock
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
}

/// Serve `/video/frame.jpg?f=<Hz>`: the latest picture.
pub async fn frame(mut sock: tokio::net::TcpStream, path: &str) {
    let Some(freq) = carrier(path) else {
        return plain(&mut sock, "404 Not Found", "no such video carrier (use ?f=<Hz>)").await;
    };
    let jpeg = tokio::task::spawn_blocking(move || hub().jpeg(freq)).await.ok().flatten();
    let Some((_, jpeg)) = jpeg else {
        return plain(&mut sock, "404 Not Found", "no picture yet").await;
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nCache-Control: no-cache, no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        jpeg.len()
    );
    if sock.write_all(head.as_bytes()).await.is_ok() {
        let _ = sock.write_all(&jpeg).await;
    }
}

/// Serve `/video/stream?f=<Hz>[&fps=<n>]` on `sock` until the client goes
/// away: one JPEG per new picture, at most `fps` a second (default 25).
pub async fn stream(mut sock: tokio::net::TcpStream, path: &str) {
    let Some(freq) = carrier(path) else {
        return plain(&mut sock, "404 Not Found", "no such video carrier (use ?f=<Hz>)").await;
    };
    let fps = query(path, "fps").and_then(|v| v.parse::<f64>().ok()).unwrap_or(25.0).clamp(0.2, 60.0);
    let min_gap = std::time::Duration::from_secs_f64(1.0 / fps);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={BOUNDARY}\r\n\
         Cache-Control: no-cache, no-store\r\nConnection: close\r\n\r\n"
    );
    if sock.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let _ = sock.set_nodelay(true);
    tracing::debug!("dashboard viewer on video carrier {freq}");
    let mut rx = hub().subscribe();
    let (mut rd, mut wr) = sock.into_split();
    let mut scratch = [0u8; 256];
    let mut sent_seq = 0u64;
    let mut last_sent: Option<tokio::time::Instant> = None;
    // Start with the picture there is, then follow the notices.
    let mut pending = true;
    loop {
        if pending && last_sent.is_none_or(|t| t.elapsed() >= min_gap) {
            pending = false;
            let jpeg = tokio::task::spawn_blocking(move || hub().jpeg(freq)).await.ok().flatten();
            if let Some((seq, jpeg)) = jpeg {
                if seq != sent_seq {
                    let part = format!(
                        "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        jpeg.len()
                    );
                    if wr.write_all(part.as_bytes()).await.is_err()
                        || wr.write_all(&jpeg).await.is_err()
                        || wr.write_all(b"\r\n").await.is_err()
                    {
                        break;
                    }
                    sent_seq = seq;
                    last_sent = Some(tokio::time::Instant::now());
                }
            }
        }
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(f) if f == freq => pending = true,
                Ok(_) => {}
                // Missed notices still mean there is a newer picture.
                Err(RecvError::Lagged(_)) => pending = true,
                Err(RecvError::Closed) => break,
            },
            // A picture that came too soon after the last one is sent when
            // the gap is over.
            _ = tokio::time::sleep(min_gap), if pending => {}
            // The viewer sends nothing after its request, so a read
            // returning means it hung up.
            r = rd.read(&mut scratch) => if matches!(r, Ok(0) | Err(_)) { break },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values() {
        assert_eq!(query("/video/stream?f=5800000000&fps=10", "fps"), Some("10"));
        assert_eq!(query("/video", "f"), None);
        assert!(serde_json::from_str::<serde_json::Value>(&state_json()).is_ok());
    }
}
