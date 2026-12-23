//! A short capture replay is over before the feed gateway has connected; its
//! detections must still arrive. Against the real binary and a mock gateway
//! that starts its handshake late.

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HELLO: u8 = 0x01;
const WELCOME: u8 = 0x02;
const OPEN: u8 = 0x03;
const OPENED: u8 = 0x04;
const DATA: u8 = 0x10;
const STREAM: u8 = 0x20;

fn frame(t: u8, payload: &[u8]) -> Vec<u8> {
    let n = payload.len();
    let mut b = vec![t, (n >> 16) as u8, (n >> 8) as u8, n as u8];
    b.extend_from_slice(payload);
    b
}

/// A feed gateway over TLS that connects `delay` after it is started, lists
/// the drone modes in the xng format and opens every feed. Returns its
/// `host:port` and the frames it receives.
fn mock_gateway(delay: Duration) -> (String, mpsc::Receiver<(u8, Vec<u8>)>) {
    let (addr_tx, addr_rx) = mpsc::channel();
    let (seen_tx, seen) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
            let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());
            let mut cfg = rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert.cert.der().clone()], key)
                .unwrap();
            cfg.alpn_protocols = vec![b"airframes-feed/1".to_vec()];
            let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(cfg));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            addr_tx.send(format!("localhost:{}", listener.local_addr().unwrap().port())).unwrap();
            tokio::time::sleep(delay).await;
            let (tcp, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(tcp).await.unwrap();
            let (mut r, mut w) = tokio::io::split(tls);
            loop {
                let mut h = [0u8; 4];
                if r.read_exact(&mut h).await.is_err() {
                    break;
                }
                let n = (h[1] as usize) << 16 | (h[2] as usize) << 8 | h[3] as usize;
                let mut p = vec![0u8; n];
                if r.read_exact(&mut p).await.is_err() {
                    break;
                }
                let _ = seen_tx.send((h[0], p.clone()));
                if h[0] == HELLO {
                    let ingests: Vec<_> = ["rid-wifi", "dji-droneid", "rid-bt"]
                        .iter()
                        .map(|m| serde_json::json!({ "format": "xng", "mode": m }))
                        .collect();
                    let welcome = serde_json::json!({
                        "session_id": "fs_test", "stats_s": 30,
                        "user": { "id": "42", "username": "test" },
                        "ingests": ingests,
                    });
                    w.write_all(&frame(WELCOME, welcome.to_string().as_bytes())).await.unwrap();
                } else if h[0] == STREAM && p[2] == OPEN {
                    let opened = serde_json::json!({ "ok": true, "feed_id": "fd_abc", "ownership": "owned" });
                    let mut inner = p[0..2].to_vec();
                    inner.extend_from_slice(&frame(OPENED, opened.to_string().as_bytes()));
                    w.write_all(&frame(STREAM, &inner)).await.unwrap();
                }
            }
        });
    });
    (addr_rx.recv().unwrap(), seen)
}

/// Run `xng <args>` with the Airframes feed pointed at a gateway that
/// connects late, and return the DATA frames it got and how many messages
/// the command decoded (its own JSONL output).
fn data_frames_from(args: &[&str]) -> (Vec<Vec<u8>>, usize) {
    let (endpoint, seen) = mock_gateway(Duration::from_secs(2));
    let state = std::env::temp_dir().join(format!("xng-gateway-test-{}-{}", std::process::id(), args[0]));
    std::fs::create_dir_all(&state).unwrap();
    let jsonl = state.join("decoded.jsonl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_xng"))
        .args(args)
        .arg("--jsonl")
        .arg(&jsonl)
        .args(["--feed-airframes", "--station-id", "XX-TEST", "--airframes-drones"])
        .args(["--airframes-transport", "tls", "--airframes-quic-insecure", "--airframes-quic-endpoint", &endpoint])
        .env("XNG_STATE_DIR", &state)
        // The uplink keeps an instance id under the config directory.
        .env("XDG_CONFIG_HOME", &state)
        .env("APPDATA", &state)
        .env("HOME", &state)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("{} is still running", args[0]);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{}: {status}", args[0]);
    // The mock hands frames over from its own thread.
    let mut data = Vec::new();
    while let Ok((t, p)) = seen.recv_timeout(Duration::from_millis(500)) {
        if t == STREAM && p[2] == DATA {
            data.push(p);
        }
    }
    let decoded = std::fs::read_to_string(&jsonl).unwrap_or_default().lines().count();
    let _ = std::fs::remove_dir_all(&state);
    (data, decoded)
}

#[test]
fn a_short_wifi_capture_reaches_a_gateway_that_connects_late() {
    let pcap = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/xng-wifi/tests/data/odid_wifi_sample.pcap");
    let (data, decoded) = data_frames_from(&["wifi", "--pcap", pcap]);
    assert!(decoded > 0, "the capture decoded nothing");
    assert_eq!(data.len(), decoded, "detections that reached the gateway, of those decoded");
}

#[test]
fn a_short_bluetooth_capture_reaches_a_gateway_that_connects_late() {
    let pcapng = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/xng-mode-rid-bt/tests/data/odid_bt5_lr_sample.pcapng");
    let (data, decoded) = data_frames_from(&["decode", "--mode", "rid-bt", pcapng]);
    assert!(decoded > 0, "the capture decoded nothing");
    assert_eq!(data.len(), decoded, "detections that reached the gateway, of those decoded");
}
