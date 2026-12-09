//! `xng decode --mode rid-bt <capture>`: drone Remote ID over Bluetooth from
//! a sniffer or host capture (pcap, pcapng, btsnoop). The capture can be a
//! file, a named pipe, or `-` for stdin, so a running sniffer can feed it
//! live. Decoded drones go onto the bus like any other mode, so every output
//! and the dashboard work.

use crate::bus::MessageBus;
use crate::runtime::{self, OutputConfig};
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use xng_mode_rid_bt::{CaptureReader, CaptureStats, ReceiverStats, RidBtDecoder};
use xng_types::{AppInfo, Message, Mode, Provenance, SdrInfo, StationIdentity};

/// What a capture decoded to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub capture: CaptureStats,
    pub receiver: ReceiverStats,
    /// Messages published.
    pub messages: u64,
    /// Frames that were Remote ID at the Bluetooth layer but not valid Open
    /// Drone ID.
    pub undecodable: u64,
}

/// Decode a capture stream, handing each message to `sink`. Stops early when
/// `sink` returns `false`.
pub fn decode_stream<R: Read>(
    input: R,
    station: &StationIdentity,
    mut sink: impl FnMut(Message) -> bool,
) -> std::io::Result<Summary> {
    let mut reader = CaptureReader::new(input)?;
    let mut decoder = RidBtDecoder::new();
    let source = Provenance {
        station: station.clone(),
        app: AppInfo::xng(),
        sdr: Some(SdrInfo { id: "capture".into(), driver: "bluetooth".into(), serial: None }),
        channel: None,
    };
    let mut messages = 0;
    'outer: while let Some(batch) = reader.next_batch()? {
        for adv in &batch {
            if let Some(msg) = decoder.push(adv, chrono::Utc::now(), &source) {
                messages += 1;
                if !sink(msg) {
                    break 'outer;
                }
            }
        }
    }
    Ok(Summary { capture: reader.stats(), receiver: decoder.stats(), messages, undecodable: decoder.undecodable })
}

pub fn run(file: &Path, station_ident: String, outputs: OutputConfig) -> anyhow::Result<()> {
    let is_stdin = file.as_os_str() == "-";
    let input: Box<dyn Read + Send> = if is_stdin {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(file).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?)
    };
    let station = StationIdentity::new(station_ident);
    let stop = Arc::new(AtomicBool::new(false));
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let bus = MessageBus::new();
        let desc = vec![serde_json::json!({
            "sdr": if is_stdin { "stdin".to_string() } else { file.display().to_string() },
            "mode": Mode::RidBt.as_str(),
            "center_mhz": 2441.0,
            "channels": [2402.0, 2426.0, 2480.0],
            "sample_rate": 0.0,
        })];
        let output_tasks = runtime::spawn_outputs(&bus, &outputs, &station, &desc);
        runtime::spawn_interrupt_handler(stop.clone(), "session");

        // The read blocks (a pipe from a live sniffer never ends), so it
        // runs on its own thread and the session ends without waiting on it.
        let (done_tx, mut done_rx) = tokio::sync::mpsc::channel(1);
        std::thread::Builder::new().name("xng-rid-bt".into()).spawn({
            let (bus, station, stop) = (bus.clone(), station.clone(), stop.clone());
            move || {
                let result = decode_stream(BufReader::new(input), &station, |msg| {
                    bus.publish(msg);
                    !stop.load(Ordering::Relaxed)
                });
                drop(bus);
                let _ = done_tx.blocking_send(result);
            }
        })?;
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(100));
        let result = loop {
            tokio::select! {
                r = done_rx.recv() => break r,
                _ = poll.tick() => if stop.load(Ordering::Relaxed) { break None },
            }
        };

        drop(bus); // close the channel so outputs drain and exit
        for t in output_tasks {
            if let Err(e) = t.await? {
                tracing::warn!("output error: {e}");
            }
        }
        match result {
            Some(Ok(s)) => {
                tracing::info!(
                    "capture: {} record(s), {} advertisement(s), {} with a bad CRC",
                    s.capture.records,
                    s.capture.advertisements,
                    s.capture.crc_bad
                );
                tracing::info!(
                    "remote id: {} frame(s), {} bad CRC, {} duplicate(s), {} missed by counter, {} not decodable",
                    s.receiver.frames,
                    s.receiver.crc_bad,
                    s.receiver.duplicates,
                    s.receiver.missed,
                    s.undecodable
                );
                if s.capture.unsupported > 0 {
                    tracing::warn!(
                        "{} record(s) in a link type this mode does not read (it reads 187, 201, 251, 256, 272 and btsnoop)",
                        s.capture.unsupported
                    );
                }
                tracing::info!("session complete: {} message(s) decoded", s.messages);
                Ok(())
            }
            Some(Err(e)) => Err(anyhow::anyhow!("{}: {e}", file.display())),
            None => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::MessageBody;

    fn corpus(name: &str) -> std::fs::File {
        let path = format!("{}/crates/xng-mode-rid-bt/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::File::open(path).unwrap()
    }

    #[test]
    fn decodes_the_long_range_sample_to_drone_messages() {
        let station = StationIdentity::new("TEST");
        let mut msgs = Vec::new();
        let s = decode_stream(BufReader::new(corpus("odid_bt5_lr_sample.pcapng")), &station, |m| {
            msgs.push(m);
            true
        })
        .unwrap();
        assert_eq!((s.capture.records, s.capture.crc_bad), (274, 30));
        assert_eq!((s.receiver.frames, s.receiver.crc_bad, s.receiver.missed), (244, 28, 34));
        assert_eq!((s.messages, s.undecodable), (225, 19));
        assert_eq!(msgs.len(), 225);
        assert!(msgs.iter().all(|m| m.mode == Mode::RidBt && m.source.station.ident == "TEST"));
        let MessageBody::Drone { protocol, details, .. } = &msgs[224].body else { panic!("not a drone") };
        assert_eq!(protocol, "open_drone_id");
        assert_eq!(details["id"], "SSEVTFG93700070");
    }

    #[test]
    fn the_sink_can_stop_the_stream() {
        let station = StationIdentity::new("TEST");
        let mut n = 0;
        let s = decode_stream(BufReader::new(corpus("bt4_legacy_btmon.btsnoop")), &station, |_| {
            n += 1;
            n < 5
        })
        .unwrap();
        assert_eq!((n, s.messages), (5, 5));
    }

    #[test]
    fn not_a_capture_is_an_error() {
        let station = StationIdentity::new("TEST");
        assert!(decode_stream(&b"\x00\x01\x02\x03 IQ samples, not packets"[..], &station, |_| true).is_err());
    }
}
