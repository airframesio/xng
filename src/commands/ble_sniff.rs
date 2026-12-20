//! `xng ble-sniff` — Bluetooth LE advertising from a hardware sniffer's
//! packet capture instead of an SDR.
//!
//! A sniffer on a Bluetooth 5 radio (nRF52840 with the nRF Sniffer, TI
//! CC1352/CC26x2 with Sniffle) receives LE Coded itself and follows every
//! auxiliary pointer, so it gets the payload of every extended
//! advertisement, long-range Remote ID included. This command reads its
//! pcap (a saved file, stdin, a FIFO, or a sniffer command's stdout) and
//! puts the packets on the bus as the `ble5` and `ble` modes would.

use super::extern_cmd::{finish_outputs, runtime, spawn_outputs};
use crate::bus::MessageBus;
use crate::runtime::OutputConfig;
use chrono::{DateTime, TimeZone, Utc};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use xng_mode_ble5::capture::{Decoded, Reader, Record, Session, Stats};
use xng_types::{AppInfo, Message, MessageBody, Provenance, SignalQuality, StationIdentity};

pub struct BleSniffOpts {
    /// Capture to read; "-" is stdin. `None` with a command reads the
    /// command's stdout, `None` without one reads stdin.
    pub pcap: Option<PathBuf>,
    /// Sniffer command that writes pcap to its stdout.
    pub command: Vec<String>,
    /// Leave out Bluetooth 4 advertising.
    pub bt5_only: bool,
}

/// Capture time as a timestamp; captures without one get the present.
fn timestamp(ts: f64) -> DateTime<Utc> {
    if ts > 1.0 {
        let secs = ts.floor();
        let nanos = ((ts - secs) * 1e9) as u32;
        if let Some(t) = Utc.timestamp_opt(secs as i64, nanos.min(999_999_999)).single() {
            return t;
        }
    }
    Utc::now()
}

/// Messages for one record. A sniffer reports signal level in dBm and
/// nothing about noise or carrier offset.
pub fn messages(
    session: &mut Session,
    rec: &Record,
    station: &StationIdentity,
    bt5_only: bool,
) -> Vec<Message> {
    let when = timestamp(rec.ts);
    let source = || Provenance { station: station.clone(), app: AppInfo::xng(), sdr: None, channel: None };
    session
        .push(rec)
        .into_iter()
        .flat_map(|d| one(d, when, capture_clock(rec.ts), bt5_only, &source))
        .collect()
}

/// Capture time for rate limiting. A record without a timestamp (pcapng
/// Simple Packet Block, `ts` 0) gets the time since the first such record.
fn capture_clock(ts: f64) -> f64 {
    if ts != 0.0 {
        return ts;
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Whether a drone sighting for `addr` is due: one per address every
/// [`xng_mode_bluetooth::DRONE_REPORT_S`] seconds of capture time, however
/// many advertising channels the sniffer hears it on.
fn sighting_due(addr: [u8; 6], ts: f64) -> bool {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<[u8; 6], f64>>> = std::sync::Mutex::new(None);
    let mut guard = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = guard.get_or_insert_with(Default::default);
    if last.len() > 1024 {
        last.retain(|_, t| ts >= *t && ts - *t < xng_mode_bluetooth::DRONE_REPORT_S);
    }
    match last.get(&addr) {
        Some(&t) if ts >= t && ts - t < xng_mode_bluetooth::DRONE_REPORT_S => false,
        _ => {
            last.insert(addr, ts);
            true
        }
    }
}

fn one(
    d: Decoded,
    when: DateTime<Utc>,
    ts: f64,
    bt5_only: bool,
    source: &dyn Fn() -> Provenance,
) -> Vec<Message> {
    match d {
            Decoded::Bt5(r) => {
                let mut m = xng_mode_ble5::to_message(&r, when, source());
                let rssi = (r.packet.rssi_dbfs != 0.0).then_some(r.packet.rssi_dbfs);
                m.signal = SignalQuality { rssi_db: rssi, ..Default::default() };
                // Measurements only xng's own demodulator makes.
                let (MessageBody::Bluetooth { details, .. } | MessageBody::Drone { details, .. }) = &mut m.body
                else {
                    return vec![m];
                };
                let strip = |v: &mut serde_json::Value| {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("cfo_hz");
                        o.remove("snr_db");
                    }
                };
                strip(details);
                if let Some(link) = details.get_mut("link") {
                    strip(link);
                }
                vec![m]
            }
            Decoded::Legacy(a, channel) => {
                if bt5_only {
                    return Vec::new();
                }
                let freq = xng_mode_ble5::ll::channel_freq_hz(channel).unwrap_or(0);
                let signal = SignalQuality { rssi_db: a.rssi_db, ..Default::default() };
                let mut m = xng_mode_bluetooth::ble_report_to_message(&a, freq, signal.clone(), None, source());
                m.timestamp = when;
                // A drone flown over Bluetooth, named by what it advertises.
                let sighting = xng_mode_bluetooth::ble_drone_sighting(&a, freq, signal, source())
                    .filter(|_| a.adv_addr.is_some_and(|addr| sighting_due(addr, ts)))
                    .map(|mut s| {
                        s.timestamp = when;
                        s
                    });
                std::iter::once(m).chain(sighting).collect()
            }
    }
}

fn open(opts: &BleSniffOpts) -> anyhow::Result<(Box<dyn Read + Send>, Option<std::process::Child>)> {
    if !opts.command.is_empty() {
        anyhow::ensure!(opts.pcap.is_none(), "give either --pcap or a sniffer command, not both");
        tracing::info!("spawning: {}", opts.command.join(" "));
        let mut child = std::process::Command::new(&opts.command[0])
            .args(&opts.command[1..])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("could not start {:?}: {e}", opts.command[0]))?;
        let out = child.stdout.take().expect("piped stdout");
        return Ok((Box::new(out), Some(child)));
    }
    match &opts.pcap {
        Some(p) if p.as_os_str() != "-" => {
            let f = std::fs::File::open(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
            Ok((Box::new(std::io::BufReader::new(f)), None))
        }
        _ => {
            tracing::info!("reading a packet capture from stdin");
            Ok((Box::new(std::io::stdin()), None))
        }
    }
}

pub fn run(opts: BleSniffOpts, station_ident: String, outputs: OutputConfig) -> anyhow::Result<()> {
    let station = StationIdentity::new(station_ident);
    let (src, mut child) = open(&opts)?;
    let rt = runtime()?;
    let result = rt.block_on(async {
        let bus = MessageBus::new();
        let tasks = spawn_outputs(&bus, &outputs, &station);
        let stop = Arc::new(AtomicBool::new(false));
        // Reading blocks (a FIFO or a live sniffer can be quiet for a long
        // time), so it has a thread of its own. The channel is bounded so a
        // large file is read no faster than the outputs take it.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Message>(64);
        let reader = std::thread::spawn({
            let (stop, station, bt5_only) = (stop.clone(), station.clone(), opts.bt5_only);
            move || -> std::io::Result<(Stats, u64)> {
                let mut session = Session::new();
                let mut other = 0u64;
                for rec in Reader::new(src) {
                    let rec = rec?;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if !matches!(rec.linktype, 251 | 256 | 272) {
                        other += 1;
                    }
                    for m in messages(&mut session, &rec, &station, bt5_only) {
                        if tx.blocking_send(m).is_err() {
                            return Ok((session.stats, other));
                        }
                    }
                }
                Ok((session.stats, other))
            }
        });
        let mut sent = 0u64;
        // A second Ctrl-C quits if an output cannot drain.
        crate::runtime::spawn_interrupt_handler(stop.clone(), "ble-sniff");
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(200));
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => {
                        bus.publish(m);
                        sent += 1;
                        // Let the outputs run: the bus drops what a slow
                        // subscriber has not taken.
                        tokio::task::yield_now().await;
                    }
                    None => break,
                },
                _ = tick.tick() => {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
            }
        }
        drop(rx);
        // Read before the drain: a signal during it must not hide a capture error.
        let stopped = stop.load(Ordering::Relaxed);
        finish_outputs(bus, tasks).await;
        if stopped {
            // The reader may be blocked on a quiet input; do not wait.
            tracing::info!("ble-sniff: stopped, {sent} message(s)");
            return Ok(());
        }
        let (stats, other) = reader
            .join()
            .map_err(|_| anyhow::anyhow!("capture reader failed"))?
            .map_err(|e| anyhow::anyhow!("reading the capture: {e}"))?;
        tracing::info!(
            "ble-sniff: {} record(s), {} packet(s), {} CRC failure(s), {} on other access addresses; {} Bluetooth 5 and {} Bluetooth 4 report(s), {sent} message(s)",
            stats.records, stats.packets, stats.crc_failures, stats.not_advertising, stats.bt5, stats.legacy
        );
        if stats.records > 0 && other == stats.records {
            anyhow::bail!(
                "no Bluetooth LE link-layer records in this capture (need link type 251, 256 or 272; a capture from an HCI adapter or btmon is not one)"
            );
        }
        Ok(())
    });
    // An output stuck in a write can't be cancelled; do not wait for it.
    rt.shutdown_background();
    if let Some(c) = &mut child {
        let _ = c.kill();
        let _ = c.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::Mode;

    /// A real nRF Sniffer capture of long-range Remote ID (see
    /// crates/xng-mode-ble5/tests/sniffer.rs for its origin).
    const SLICE: &[u8] = include_bytes!("../../crates/xng-mode-ble5/tests/fixtures/odid_bt5_lr_slice.pcapng");

    /// A real Parrot Mambo advertisement (see
    /// crates/xng-mode-bluetooth/tests/drone_name.rs for its origin).
    #[test]
    fn a_drone_advertising_its_name_is_a_sighting_once_per_interval() {
        use xng_mode_bluetooth::ble::{AdvReport, Phy};
        let hex = "422322e6a5a83ad00201060bff4300cf190b09030001000d094d616d626f5f363735333933";
        let pdu: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let report = || AdvReport::from_pdu(&pdu, 37, Phy::Le1M, true, Some(-60.0)).unwrap();
        let source = || Provenance { station: StationIdentity::new("T"), app: AppInfo::xng(), sdr: None, channel: None };
        let when = Utc::now();
        let kinds = |ts: f64| -> Vec<bool> {
            one(Decoded::Legacy(Box::new(report()), 37), when, ts, false, &source)
                .iter()
                .map(|m| matches!(&m.body, MessageBody::Drone { protocol, .. } if protocol == "ble_drone"))
                .collect()
        };
        // The Bluetooth message, then the sighting; again a second later
        // (another channel) only the Bluetooth message; then both again.
        assert_eq!(kinds(1_700_000_000.0), vec![false, true]);
        assert_eq!(kinds(1_700_000_001.0), vec![false]);
        assert_eq!(kinds(1_700_000_006.0), vec![false, true]);
        assert!(one(Decoded::Legacy(Box::new(report()), 37), when, 1_700_000_020.0, true, &source).is_empty());
    }

    #[test]
    fn sniffer_capture_reaches_the_bus_as_drone_messages() {
        let station = StationIdentity::new("T");
        let mut session = Session::new();
        let mut all = Vec::new();
        for rec in Reader::new(SLICE) {
            all.extend(messages(&mut session, &rec.unwrap(), &station, true));
        }
        assert_eq!(all.len(), 34);
        let drones: Vec<&Message> =
            all.iter().filter(|m| matches!(m.body, MessageBody::Drone { .. })).collect();
        assert_eq!(drones.len(), 15);
        let m = drones.last().unwrap();
        assert_eq!(m.mode, Mode::Ble5);
        // Capture time, not the time of reading.
        assert_eq!(m.timestamp.format("%Y-%m").to_string(), "2023-10");
        assert!(m.signal.rssi_db.is_some_and(|r| r < -20.0));
        assert!(m.signal.snr_db.is_none());
        let MessageBody::Drone { details, .. } = &m.body else { unreachable!() };
        assert!(details["link"].get("cfo_hz").is_none());
        assert_eq!(details["link"]["phy"], "LE Coded S=8");
    }
}
