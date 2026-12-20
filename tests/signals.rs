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
