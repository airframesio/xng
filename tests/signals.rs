//! Signal handling and shutdown, against the real binary.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A classic pcap file header (little endian, radiotap), with no packets.
const PCAP_HEADER: [u8; 24] = [
    0xd4, 0xc3, 0xb2, 0xa1, 2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0, 0, 127, 0, 0, 0,
];

/// Run `command` over `capture` repeated, far more console output than a pipe
/// holds, and never read its stdout. It must still exit.
fn exits_with_stdout_unread(command: &str, capture: &[u8]) {
    let mut long = capture[..24].to_vec();
    for _ in 0..2000 {
        long.extend_from_slice(&capture[24..]);
    }
    let path = std::env::temp_dir().join(format!("xng-unread-{command}-{}.pcap", std::process::id()));
    std::fs::write(&path, long).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_xng"))
        .args([command, "--pcap"])
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("{command} is still running with its stdout unread");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let status = child.wait().unwrap();
    assert!(status.success(), "{command}: {status}");
    let _ = std::fs::remove_file(&path);
}

// A capture can't produce sondes, so its upload flags must leave the history
// of the station that does alone (the tracker prunes it on its first tick).
#[test]
fn upload_flags_do_not_prune_the_sonde_history() {
    let state = std::env::temp_dir().join(format!("xng-sonde-history-{}", std::process::id()));
    let day = (chrono::Utc::now() - chrono::Duration::days(400)).format("%Y-%m-%d").to_string();
    let flight = state.join("sondes").join(day).join("OLD.json.gz");
    std::fs::create_dir_all(flight.parent().unwrap()).unwrap();
    std::fs::write(&flight, b"x").unwrap();
    let pcap = state.join("capture.pcap");
    std::fs::write(&pcap, include_bytes!("../crates/xng-wifi/tests/data/odid_wifi_sample.pcap")).unwrap();
    for flag in ["--sondehub", "--aprs"] {
        let status = Command::new(env!("CARGO_BIN_EXE_xng"))
            .args(["wifi", "--pcap"])
            .arg(&pcap)
            .args([flag, "K1ABC"])
            .env("XNG_STATE_DIR", &state)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{flag}: {status}");
        assert!(flight.exists(), "{flag} pruned a flight from 400 days ago");
    }
    let _ = std::fs::remove_dir_all(&state);
}

// Each of these takes the whole 20 s drain limit.
#[test]
fn a_stdout_nobody_reads_does_not_hold_up_wifi() {
    let capture = include_bytes!("../crates/xng-wifi/tests/data/odid_wifi_sample.pcap");
    exits_with_stdout_unread("wifi", capture);
}

#[test]
fn a_stdout_nobody_reads_does_not_hold_up_ble_sniff() {
    let capture = include_bytes!("../crates/xng-mode-rid-bt/tests/data/bt4_legacy_ll.pcap");
    exits_with_stdout_unread("ble-sniff", capture);
}

#[test]
fn one_sigterm_ends_wifi_on_a_quiet_capture_pipe() {
    // Quiet after the capture header, and quiet before it.
    for sent in [&PCAP_HEADER[..], &[]] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_xng"))
            .args(["wifi", "--pcap", "-"])
            // The test waits for an info line.
            .env("RUST_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(sent).unwrap();
        let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
        assert!(log.any(|l| l.unwrap().contains("reading a pcap stream")), "never started reading");
        std::thread::sleep(Duration::from_millis(300));
        let kill = Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
        assert!(kill.success());
        let drain = std::thread::spawn(move || log.count());
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                panic!("still running after SIGTERM ({} header byte(s) sent)", sent.len());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status} ({} header byte(s) sent)", sent.len());
        drain.join().unwrap();
        drop(pipe);
    }
}

/// A valid ACARS line, then a line that is not UTF-8, wrapped by `xng extern`
/// (read from stdin, or from a decoder named after `--`), with a broker that
/// takes 500 ms to answer the CONNECT. The first message must still reach the
/// broker, and the input error must still fail the run.
fn extern_delivers_what_came_before_an_input_error(decoder: Option<&[&str]>) {
    use std::io::Read;
    let broker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = broker.local_addr().unwrap().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut sock, _) = broker.accept().unwrap();
        let mut buf = [0u8; 4096];
        sock.read(&mut buf).unwrap(); // CONNECT
        std::thread::sleep(Duration::from_millis(500));
        sock.write_all(&[0x20, 0x02, 0x00, 0x00]).unwrap(); // CONNACK
        let mut got = Vec::new();
        while let Ok(n @ 1..) = sock.read(&mut buf) {
            got.extend_from_slice(&buf[..n]);
            if got.windows(6).any(|w| w == b"XX0001") {
                let _ = tx.send(());
                break;
            }
        }
    });
    let line = r#"{"timestamp":1717000123,"freq":131.55,"channel":0,"level":-20,"error":0,"mode":"2","label":"H1","tail":"N1","flight":"XX0001","text":"T"}"#;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xng"));
    cmd.args(["extern", "--format", "acarsdec", "--mqtt"]).arg(format!("mqtt://{addr}"));
    if let Some(decoder) = decoder {
        cmd.arg("--").args(decoder);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    if decoder.is_none() {
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n\xff\xfe\n").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(40);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("extern did not end");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stdin);
    assert!(!child.wait().unwrap().success(), "an input error is a failed run");
    rx.recv_timeout(Duration::from_secs(5)).expect("the broker got no PUBLISH");
}

#[test]
fn extern_delivers_what_came_before_an_input_error_on_stdin() {
    extern_delivers_what_came_before_an_input_error(None);
}

#[test]
fn extern_delivers_what_came_before_an_input_error_from_a_decoder() {
    let script = format!(
        "printf '%s\\n' '{}'; printf '\\377\\376\\n'; sleep 5",
        r#"{"timestamp":1717000123,"freq":131.55,"channel":0,"level":-20,"error":0,"mode":"2","label":"H1","tail":"N1","flight":"XX0001","text":"T"}"#
    );
    extern_delivers_what_came_before_an_input_error(Some(&["sh", "-c", &script]));
}
