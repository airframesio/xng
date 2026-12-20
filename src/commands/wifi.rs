//! `xng wifi` — drone Remote ID from 802.11 frames: a pcap/pcapng capture
//! (file or stdin) or a live monitor-mode interface. Frames are decoded by
//! the Wi-Fi drone modes and published on the bus, so they reach every xng
//! output (console, JSONL, the web dashboard's drone layer).
//!
//! The SDR route to the same decoders is `xng listen --mode rid-wifi`.

use crate::bus::MessageBus;
use crate::commands::extern_cmd::{finish_outputs, runtime, spawn_outputs};
use crate::runtime::OutputConfig;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use xng_mode_droneid::WifiDroneIdDecoder;
use xng_mode_rid_wifi::RidWifiDecoder;
use xng_types::{AppInfo, Message, Provenance, StationIdentity};
use xng_wifi::capture::{ChannelHopper, MonitorCapture};
use xng_wifi::pcap::PcapReader;
use xng_wifi::WifiFrame;

/// Where frames come from and how to treat them.
pub struct WifiOpts {
    /// Capture file to replay; `-` reads a pcap stream from stdin.
    pub pcap: Option<PathBuf>,
    /// Monitor-mode interface to capture from.
    pub iface: Option<String>,
    /// Channels to hop across (empty: the built-in Remote ID plan).
    pub channels: Vec<u16>,
    /// Time on each channel.
    pub dwell: Duration,
    /// Stay on the interface's current channel.
    pub no_hop: bool,
    /// Report every beacon, including unchanged repeats.
    pub all_frames: bool,
    /// Replay a capture file at its recorded pace.
    pub realtime: bool,
}

/// The Wi-Fi drone decoders run over each frame. New Wi-Fi-borne drone
/// protocols are added here.
struct WifiDecoders {
    rid: RidWifiDecoder,
    /// DJI's own DroneID element (older and Wi-Fi-link DJI drones).
    dji: WifiDroneIdDecoder,
}

impl WifiDecoders {
    fn new(all_frames: bool) -> Self {
        let mut rid = RidWifiDecoder::new();
        if all_frames {
            rid.set_dedup(None);
        }
        let mut dji = WifiDroneIdDecoder::new();
        dji.set_report_repeats(all_frames);
        Self { rid, dji }
    }

    fn decode(&mut self, frame: &WifiFrame, source: &Provenance) -> Vec<Message> {
        let mut msgs = self.rid.handle_frame(frame, None, source);
        if frame.fcs_usable() {
            msgs.extend(self.dji.handle_frame(
                &frame.data,
                frame.timestamp,
                frame.frequency_hz,
                frame.rssi_dbm.map(f32::from),
                source,
            ));
        }
        msgs
    }

    fn summary(&self) -> String {
        let s = self.rid.stats();
        let d = self.dji.stats();
        let dji = if d.elements > 0 {
            format!("; DJI DroneID: {} element(s), {} message(s)", d.elements, d.messages)
        } else {
            String::new()
        };
        format!(
            "{} frame(s), {} bad FCS, {} beacon(s), {} Remote ID element(s), {} NAN Remote ID \
             frame(s) ({} repeat(s) suppressed, {} malformed), {} message(s), {} transmitter(s)",
            s.frames,
            s.bad_fcs,
            s.beacons,
            s.rid_elements,
            s.nan_frames,
            s.duplicates,
            s.malformed,
            s.messages,
            self.rid.drones()
        ) + &dji
    }
}

fn replay<R: std::io::Read>(
    mut reader: PcapReader<R>,
    opts: &WifiOpts,
    decoders: &mut WifiDecoders,
    source: &Provenance,
    bus: &MessageBus,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let mut first: Option<(chrono::DateTime<chrono::Utc>, std::time::Instant)> = None;
    while !stop.load(Ordering::Relaxed) {
        let frame = match reader.next_frame() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            // A capture cut off mid-packet (a killed tcpdump) still yields
            // everything before the cut.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                // A stop that cut the read short is not news.
                if !stop.load(Ordering::Relaxed) {
                    tracing::warn!("capture ends mid-packet: {e}");
                }
                break;
            }
            Err(e) => return Err(e.into()),
        };
        if opts.realtime {
            let (t0, started) = *first.get_or_insert((frame.timestamp, std::time::Instant::now()));
            if let Ok(offset) = frame.timestamp.signed_duration_since(t0).to_std() {
                let wait = offset.saturating_sub(started.elapsed());
                // Never sleep long in one go, so Ctrl-C stays responsive.
                let mut left = wait.min(Duration::from_secs(3600));
                while !left.is_zero() && !stop.load(Ordering::Relaxed) {
                    let step = left.min(Duration::from_millis(100));
                    std::thread::sleep(step);
                    left -= step;
                }
            }
        }
        for msg in decoders.decode(&frame, source) {
            bus.publish(msg);
        }
    }
    Ok(())
}

fn capture(
    iface: &str,
    opts: &WifiOpts,
    decoders: &mut WifiDecoders,
    source: &Provenance,
    bus: &MessageBus,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let mut cap = MonitorCapture::open(iface)?;
    let plan: &[u16] =
        if opts.channels.is_empty() { xng_wifi::channels::RID_HOP_PLAN } else { &opts.channels };
    let mut hopper = (!opts.no_hop).then(|| ChannelHopper::new(iface, plan, opts.dwell));
    match &hopper {
        Some(h) => tracing::info!(
            "capturing on {iface}, hopping channels {:?} every {} ms",
            dedup_order(h.plan()),
            opts.dwell.as_millis()
        ),
        None => tracing::info!("capturing on {iface}, staying on its current channel"),
    }
    let mut last_report = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if let Some(h) = &mut hopper {
            if let Err(e) = h.tick() {
                // Hopping is a help, not a requirement: keep listening on
                // whatever channel the interface is on.
                tracing::warn!("channel hopping stopped: {e}");
                hopper = None;
            }
        }
        if let Some(frame) = cap.next_frame(Duration::from_millis(50))? {
            for msg in decoders.decode(&frame, source) {
                bus.publish(msg);
            }
        }
        if last_report.elapsed() >= Duration::from_secs(60) {
            tracing::info!("wifi: {}", decoders.summary());
            last_report = std::time::Instant::now();
        }
    }
    Ok(())
}

fn dedup_order(plan: &[u16]) -> Vec<u16> {
    let mut seen = Vec::new();
    for c in plan {
        if !seen.contains(c) {
            seen.push(*c);
        }
    }
    seen
}

pub fn run(opts: WifiOpts, station_ident: String, outputs: OutputConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        opts.pcap.is_some() != opts.iface.is_some(),
        "give exactly one input: --pcap <file|-> or --iface <monitor interface>"
    );
    let station = StationIdentity::new(station_ident);
    let source =
        Provenance { station: station.clone(), app: AppInfo::xng(), sdr: None, channel: None };
    let rt = runtime()?;
    let result = rt.block_on(async {
        let bus = MessageBus::new();
        let tasks = spawn_outputs(&bus, &outputs, &station);
        let stop = Arc::new(AtomicBool::new(false));
        // A second Ctrl-C quits if an output cannot drain.
        crate::runtime::spawn_interrupt_handler(stop.clone(), "wifi");
        let worker = tokio::task::spawn_blocking({
            let (bus, stop) = (bus.clone(), stop.clone());
            move || -> anyhow::Result<String> {
                let mut decoders = WifiDecoders::new(opts.all_frames);
                match (&opts.pcap, &opts.iface) {
                    (Some(path), _) if path.as_os_str() == "-" => {
                        tracing::info!("reading a pcap stream from stdin");
                        match PcapReader::new(xng_sdr::file::StoppableStdin::new()) {
                            Ok(reader) => replay(reader, &opts, &mut decoders, &source, &bus, &stop)?,
                            // Stopped before the header arrived: not a bad capture.
                            Err(e) if stopped_before_header(&e, &stop) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    (Some(path), _) => {
                        let reader = PcapReader::open(path).map_err(|e| {
                            anyhow::anyhow!("cannot read capture {}: {e}", path.display())
                        })?;
                        replay(reader, &opts, &mut decoders, &source, &bus, &stop)?;
                    }
                    (None, Some(iface)) => {
                        capture(iface, &opts, &mut decoders, &source, &bus, &stop)?
                    }
                    (None, None) => unreachable!("checked above"),
                }
                Ok(decoders.summary())
            }
        });
        let result = worker.await;
        finish_outputs(bus, tasks).await;
        let summary = result.map_err(|e| anyhow::anyhow!("wifi worker failed: {e}"))??;
        tracing::info!("wifi session: {summary}");
        Ok(())
    });
    // An output stuck in a write can't be cancelled; do not wait for it.
    rt.shutdown_background();
    result
}

/// A stop hides only a header that the stop cut short, not a bad capture.
fn stopped_before_header(e: &std::io::Error, stop: &AtomicBool) -> bool {
    e.kind() == std::io::ErrorKind::UnexpectedEof && stop.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_hides_only_a_cut_header() {
        let stopped = AtomicBool::new(true);
        let cut = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        let bad = std::io::Error::from(std::io::ErrorKind::InvalidData);
        assert!(stopped_before_header(&cut, &stopped));
        assert!(!stopped_before_header(&bad, &stopped));
        assert!(!stopped_before_header(&cut, &AtomicBool::new(false)));
    }
}
