//! Drone Remote ID over Wi-Fi beacons.
//!
//! Remote ID modules and drones announce themselves in ordinary 802.11
//! beacons: a vendor-specific element carries an Open Drone ID message
//! pack (ASTM F3411-22a, ASD-STAN EN 4709-002) or, on older French
//! equipment, the national "signalement électronique" record. This crate
//! finds those elements in 802.11 frames and turns them into normalized
//! drone messages.
//!
//! ```text
//! pcap / pcapng ───────────┐
//! monitor-mode interface ──┼─► xng_wifi::WifiFrame ─► [beacon::extract]
//! SDR IQ ─► xng_wifi::dsss ┘        │
//!                                   ├─ FA-0B-BC / 0x0D ─► xng_odid (F3411 messages)
//!                                   └─ 6A-5C-35 / 0x01 ─► [france::FrenchBeacon]
//!                                              ▼
//!                               xng_types::Message (MessageBody::Drone)
//! ```
//!
//! The 802.11 input layer lives in `xng-wifi` and the F3411 message layer
//! in `xng-odid`; both are shared with the other drone modes. See
//! PROVENANCE.md for sources and the reference decoders this is tested
//! against.

pub mod beacon;
pub mod france;
/// The maker table, shared with the Bluetooth receiver.
pub use xng_types::drone_maker as maker;

use beacon::{Payload, RidBeacon};
use chrono::{DateTime, Duration, Utc};
use num_complex::Complex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use xng_odid::{Frame, Tracker, Transport};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};
use xng_wifi::dsss::{DsssReceiver, DsssStats};
use xng_wifi::{mac_to_string, WifiFrame};

/// `protocol` of the drone messages built from the French beacon.
pub const PROTOCOL_FRANCE: &str = "french_rid";
/// Protocol of a Wi-Fi drone recognised by its maker (no Remote ID in the beacon).
pub const PROTOCOL_WIFI_DRONE: &str = "wifi_drone";
/// Seconds between reports of the same drone access point.
pub const MAKER_REPORT_S: i64 = 5;
/// 2.4 GHz channel 6, where most beacon Remote ID is sent.
pub const DEFAULT_FREQUENCY_HZ: u64 = 2_437_000_000;
/// Capture rate for the SDR path.
pub const SDR_SAMPLE_RATE: f64 = xng_wifi::dsss::DEFAULT_SAMPLE_RATE;

/// Counters for one decoder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// 802.11 frames offered.
    pub frames: u64,
    /// Frames dropped because their FCS failed.
    pub bad_fcs: u64,
    /// Beacons and probe responses inspected.
    pub beacons: u64,
    /// Remote ID elements found.
    pub rid_elements: u64,
    /// Elements whose content did not parse.
    pub malformed: u64,
    /// Repeats of an unchanged element suppressed.
    pub duplicates: u64,
    /// Messages produced.
    pub messages: u64,
    /// NAN Service Discovery Frames carrying the Remote ID service.
    pub nan_frames: u64,
    /// Beacons without Remote ID whose network name or address block is a
    /// drone maker's.
    pub maker_sightings: u64,
}

/// Where a Remote ID payload was found, for the `link` details.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkInfo {
    pub ssid: Option<String>,
    pub bssid: Option<[u8; 6]>,
    /// Channel the receiver was tuned to.
    pub channel: Option<u16>,
    /// Channel the transmitter advertises (DS Parameter Set).
    pub ds_channel: Option<u8>,
    pub rate_kbps: Option<u32>,
    /// `beacon`, `probe_response`, or what another transport supplies.
    pub frame: &'static str,
    /// True when an FCS was present and verified.
    pub fcs_checked: bool,
    /// Signal level unit: `dBm` from a Wi-Fi adapter, `dBFS` from an SDR.
    pub rssi_unit: Option<&'static str>,
}

/// Turns 802.11 frames into drone messages, remembering each transmitter
/// so a frame that carries only part of the picture still names its drone.
pub struct RidWifiDecoder {
    tracker: Tracker,
    /// Last element seen per (sender, format) for repeat suppression.
    last: HashMap<([u8; 6], u8), (Vec<u8>, DateTime<Utc>)>,
    dedup: Option<Duration>,
    default_frequency_hz: u64,
    stats: Stats,
    /// When each drone access point was last reported by its maker.
    maker_seen: HashMap<[u8; 6], DateTime<Utc>>,
}

impl Default for RidWifiDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl RidWifiDecoder {
    pub fn new() -> Self {
        Self {
            tracker: Tracker::default(),
            last: HashMap::new(),
            dedup: Some(Duration::milliseconds(900)),
            default_frequency_hz: 0,
            stats: Stats::default(),
            maker_seen: HashMap::new(),
        }
    }

    /// A transmitter repeats its beacon several times a second while the
    /// content changes about once a second. By default an element identical
    /// to the sender's previous one is reported at most once per 900 ms;
    /// `None` reports every beacon.
    pub fn set_dedup(&mut self, window: Option<Duration>) {
        self.dedup = window;
    }

    /// Frequency to report when a frame does not carry one (bare pcap).
    pub fn set_default_frequency(&mut self, hz: u64) {
        self.default_frequency_hz = hz;
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Transmitters currently tracked.
    pub fn drones(&self) -> usize {
        self.tracker.len()
    }

    /// Decode one frame. `level_dbfs` is the SDR signal level when the
    /// frame did not come from a Wi-Fi adapter.
    pub fn handle_frame(
        &mut self,
        frame: &WifiFrame,
        level_dbfs: Option<f32>,
        source: &Provenance,
    ) -> Vec<Message> {
        self.stats.frames += 1;
        if !frame.fcs_usable() {
            self.stats.bad_fcs += 1;
            return Vec::new();
        }
        // Remote ID as a NAN publish arrives in an action frame.
        if let Some(msg) = self.handle_nan(frame, level_dbfs, source) {
            return msg.into_iter().collect();
        }
        if !beacon::is_candidate(frame) {
            return Vec::new();
        }
        self.stats.beacons += 1;
        let mut out = Vec::new();
        let mut rid_elements = 0;
        for b in beacon::extract(frame) {
            rid_elements += 1;
            self.stats.rid_elements += 1;
            let link = LinkInfo {
                ssid: b.ssid.clone(),
                bssid: Some(b.bssid),
                channel: frame.channel,
                ds_channel: b.ds_channel,
                rate_kbps: frame.rate_kbps,
                frame: if b.probe_response { "probe_response" } else { "beacon" },
                fcs_checked: frame.fcs_ok == Some(true),
                rssi_unit: match (frame.rssi_dbm, level_dbfs) {
                    (Some(_), _) => Some("dBm"),
                    (None, Some(_)) => Some("dBFS"),
                    _ => None,
                },
            };
            let rssi = frame.rssi_dbm.map(f32::from).or(level_dbfs);
            let frequency_hz = self.frequency_of(frame, &b);
            let msg = match &b.payload {
                Payload::Odid { counter, messages } => self.handle_odid(
                    Transport::WifiBeacon,
                    b.sender,
                    *counter,
                    messages,
                    frame.timestamp,
                    frequency_hz,
                    rssi,
                    &link,
                    Some(frame.data.clone()),
                    source,
                ),
                Payload::France(tlv) => self.handle_france(
                    &b,
                    tlv,
                    frame.timestamp,
                    frequency_hz,
                    rssi,
                    &link,
                    Some(frame.data.clone()),
                    source,
                ),
            };
            out.extend(msg);
        }
        if rid_elements == 0 {
            // No Remote ID in it: still a drone if a drone maker built it.
            out.extend(self.handle_maker(frame, level_dbfs, source));
        }
        out
    }

    /// A beacon from an access point a drone maker built (see [`maker`]).
    /// Reported once per access point every [`MAKER_REPORT_S`] seconds.
    fn handle_maker(&mut self, frame: &WifiFrame, level_dbfs: Option<f32>, source: &Provenance) -> Option<Message> {
        let mac = frame.mac()?;
        let ies = frame.beacon_ies()?;
        let ssid = xng_wifi::ssid(ies);
        let bssid = mac.addr3;
        let m = maker::identify(ssid.as_deref(), &bssid)?;
        if self.dedup.is_some() {
            let now = frame.timestamp;
            if self.maker_seen.len() > 4096 {
                self.maker_seen.retain(|_, t| now.signed_duration_since(*t) < Duration::seconds(300));
            }
            if let Some(t) = self.maker_seen.get(&bssid) {
                if now >= *t && now.signed_duration_since(*t) < Duration::seconds(MAKER_REPORT_S) {
                    return None;
                }
            }
            self.maker_seen.insert(bssid, now);
        }
        let ds_channel = xng_wifi::ds_channel(ies);
        let link = LinkInfo {
            ssid: ssid.clone(),
            bssid: Some(bssid),
            channel: frame.channel,
            ds_channel,
            rate_kbps: frame.rate_kbps,
            frame: if mac.subtype == xng_wifi::SUBTYPE_PROBE_RESP { "probe_response" } else { "beacon" },
            fcs_checked: frame.fcs_ok == Some(true),
            rssi_unit: match (frame.rssi_dbm, level_dbfs) {
                (Some(_), _) => Some("dBm"),
                (None, Some(_)) => Some("dBFS"),
                _ => None,
            },
        };
        let name = match m.model {
            Some(model) => format!("{} {}", m.manufacturer, model),
            None => format!("{} device", m.manufacturer),
        };
        let description = match &ssid {
            Some(s) if !s.is_empty() => format!("{name} (Wi-Fi network {s})"),
            _ => name,
        };
        let mut d = Map::new();
        d.insert("id".into(), json!(mac_to_string(&bssid)));
        d.insert("transport".into(), json!(Transport::WifiBeacon.as_str()));
        d.insert("sender".into(), json!(mac_to_string(&mac.addr2)));
        d.insert("description".into(), json!(description));
        d.insert("manufacturer".into(), json!(m.manufacturer));
        if let Some(model) = m.model {
            d.insert("model".into(), json!(model));
        }
        d.insert("matched_by".into(), json!(m.matched_by));
        d.insert("confidence".into(), json!(m.confidence));
        d.insert("emergency".into(), json!(false));
        d.insert("link".into(), link_json(&link));
        let frequency_hz = frame
            .frequency_hz
            .or_else(|| ds_channel.and_then(|c| xng_wifi::channels::channel_to_mhz(c as u16)).map(|m| m as u64 * 1_000_000))
            .unwrap_or(self.default_frequency_hz);
        self.stats.maker_sightings += 1;
        self.stats.messages += 1;
        Some(Message {
            mode: Mode::RidWifi,
            timestamp: frame.timestamp,
            frequency_hz,
            signal: SignalQuality { rssi_db: frame.rssi_dbm.map(f32::from).or(level_dbfs), ..Default::default() },
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Drone {
                protocol: PROTOCOL_WIFI_DRONE.into(),
                kind: "sighting".into(),
                details: Value::Object(d),
            },
            raw: Some(frame.data.clone()),
            source: source.clone(),
        })
    }

    /// Remote ID from a Wi-Fi NAN Service Discovery Frame. The outer
    /// `None` means the frame is not one; the inner one that it was a
    /// repeat or did not decode. The NAN layer is `xng-mode-rid-nan`; its
    /// link fields (cluster ID, instance, conformance anomalies) go in
    /// `link.nan`.
    fn handle_nan(
        &mut self,
        frame: &WifiFrame,
        level_dbfs: Option<f32>,
        source: &Provenance,
    ) -> Option<Option<Message>> {
        let (hdr, nan) = xng_mode_rid_nan::parse_mpdu(&frame.data).ok()?;
        if nan.kind != xng_mode_rid_nan::FrameKind::ServiceDiscovery {
            return None;
        }
        let rid = nan.remote_id()?;
        self.stats.nan_frames += 1;
        let frequency_hz = frame.frequency_hz.unwrap_or(self.default_frequency_hz);
        let link = LinkInfo {
            ssid: None,
            bssid: Some(hdr.addr3),
            channel: frame.channel,
            ds_channel: None,
            rate_kbps: frame.rate_kbps,
            frame: "nan_sdf",
            fcs_checked: frame.fcs_ok == Some(true),
            rssi_unit: match (frame.rssi_dbm, level_dbfs) {
                (Some(_), _) => Some("dBm"),
                (None, Some(_)) => Some("dBFS"),
                _ => None,
            },
        };
        let rx = xng_mode_rid_nan::RxInfo {
            frequency_hz: frame.frequency_hz,
            rate_kbps: frame.rate_kbps,
        };
        let mut msg = self.handle_odid(
            Transport::WifiNan,
            hdr.addr2,
            rid.message_counter,
            rid.odid,
            frame.timestamp,
            frequency_hz,
            frame.rssi_dbm.map(f32::from).or(level_dbfs),
            &link,
            Some(frame.data.clone()),
            source,
        );
        if let Some(Message { body: MessageBody::Drone { details: Value::Object(d), .. }, .. }) =
            &mut msg
        {
            if let (Some(Value::Object(l)), Value::Object(mut n)) =
                (d.get_mut("link"), xng_mode_rid_nan::link_json(&hdr, &nan, &rx))
            {
                // The NAN fields go in their own object: a transmitter
                // heard over beacons as well keeps one `link`, and the
                // NAN facts must not read as facts about its beacons.
                for k in ["phy", "frame", "frequency_hz", "channel", "rate_kbps"] {
                    n.remove(k);
                }
                l.insert("nan".into(), Value::Object(n));
            }
        }
        Some(msg)
    }

    /// The frequency to report: what the receiver was tuned to, else the
    /// transmitter's advertised 2.4 GHz channel, else the configured default.
    fn frequency_of(&self, frame: &WifiFrame, b: &RidBeacon) -> u64 {
        frame
            .frequency_hz
            .or_else(|| {
                b.ds_channel
                    .and_then(|c| xng_wifi::channels::channel_to_mhz(c as u16))
                    .map(|m| m as u64 * 1_000_000)
            })
            .unwrap_or(self.default_frequency_hz)
    }

    fn is_repeat(&mut self, sender: [u8; 6], format: u8, bytes: &[u8], now: DateTime<Utc>) -> bool {
        let Some(window) = self.dedup else {
            return false;
        };
        if self.last.len() > 4096 {
            self.last.retain(|_, (_, t)| now.signed_duration_since(*t) < Duration::seconds(300));
        }
        match self.last.get_mut(&(sender, format)) {
            Some((prev, t))
                if prev.as_slice() == bytes
                    && now.signed_duration_since(*t) < window
                    && now >= *t =>
            {
                true
            }
            Some(entry) => {
                *entry = (bytes.to_vec(), now);
                false
            }
            None => {
                self.last.insert((sender, format), (bytes.to_vec(), now));
                false
            }
        }
    }

    /// Decode an Open Drone ID payload found by any Wi-Fi transport (the
    /// beacon element here, or a NAN service discovery frame). `bytes` is
    /// what follows the message counter.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_odid(
        &mut self,
        transport: Transport,
        sender: [u8; 6],
        counter: u8,
        bytes: &[u8],
        timestamp: DateTime<Utc>,
        frequency_hz: u64,
        rssi_db: Option<f32>,
        link: &LinkInfo,
        raw: Option<Vec<u8>>,
        source: &Provenance,
    ) -> Option<Message> {
        let frame = match Frame::parse(transport, Some(sender), Some(counter), bytes) {
            Ok(f) if !f.messages.is_empty() => f,
            _ => {
                self.stats.malformed += 1;
                return None;
            }
        };
        // Fold every frame into the tracker, repeats included, so its
        // frame counts and last-seen times stay true.
        let state = self.tracker.update(&frame, timestamp);
        let mut key = Vec::with_capacity(bytes.len() + 1);
        key.push(counter);
        key.extend_from_slice(bytes);
        if self.is_repeat(sender, transport as u8, &key, timestamp) {
            self.stats.duplicates += 1;
            return None;
        }
        let mut msg = xng_odid::to_message(
            Mode::RidWifi,
            &frame,
            &state,
            timestamp,
            frequency_hz,
            rssi_db,
            raw,
            source.clone(),
        );
        msg.decode.crc_ok = true;
        if let MessageBody::Drone { details: Value::Object(d), .. } = &mut msg.body {
            d.insert("link".into(), link_json(link));
        }
        self.stats.messages += 1;
        Some(msg)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_france(
        &mut self,
        b: &RidBeacon,
        tlv: &[u8],
        timestamp: DateTime<Utc>,
        frequency_hz: u64,
        rssi_db: Option<f32>,
        link: &LinkInfo,
        raw: Option<Vec<u8>>,
        source: &Provenance,
    ) -> Option<Message> {
        let Some(fr) = france::FrenchBeacon::decode(tlv) else {
            self.stats.malformed += 1;
            return None;
        };
        if self.is_repeat(b.sender, 0xF0, tlv, timestamp) {
            self.stats.duplicates += 1;
            return None;
        }
        let mut d = Map::new();
        d.insert("id".into(), json!(fr.id()?));
        d.insert("transport".into(), json!(Transport::WifiBeacon.as_str()));
        d.insert("sender".into(), json!(mac_to_string(&b.sender)));
        if let Some(s) = &fr.id_ansi {
            d.insert("serial".into(), json!(s));
        }
        if let Some(id) = &fr.id_fr {
            // Trigram of the manufacturer, assigned by the French DGAC.
            d.insert("manufacturer_code".into(), json!(id.chars().take(3).collect::<String>()));
        }
        if let (Some(lat), Some(lon)) = (fr.lat, fr.lon) {
            d.insert("lat".into(), json!(lat));
            d.insert("lon".into(), json!(lon));
        }
        if let Some(v) = fr.alt_msl_m {
            d.insert("alt_msl_m".into(), json!(v));
        }
        if let Some(v) = fr.height_m {
            d.insert("height_m".into(), json!(v));
            d.insert("height_ref".into(), json!("takeoff"));
        }
        if let Some(v) = fr.speed_mps {
            d.insert("speed_mps".into(), json!(v));
        }
        if let Some(v) = fr.track_deg {
            d.insert("track_deg".into(), json!(v));
        }
        if let (Some(lat), Some(lon)) = (fr.home_lat, fr.home_lon) {
            // The French record gives the take-off point, which is the
            // closest thing it has to an operator position.
            d.insert(
                "operator".into(),
                json!({ "lat": lat, "lon": lon, "location_type": "takeoff" }),
            );
        }
        d.insert("link".into(), link_json(link));
        d.insert("french_rid".into(), json!(fr));
        self.stats.messages += 1;
        Some(Message {
            mode: Mode::RidWifi,
            timestamp,
            frequency_hz,
            signal: SignalQuality { rssi_db, ..Default::default() },
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Drone {
                protocol: PROTOCOL_FRANCE.into(),
                kind: "beacon".into(),
                details: Value::Object(d),
            },
            raw,
            source: source.clone(),
        })
    }
}

fn link_json(l: &LinkInfo) -> Value {
    let mut o = Map::new();
    o.insert("bearer".into(), json!("wifi"));
    o.insert("frame".into(), json!(l.frame));
    if let Some(s) = &l.ssid {
        o.insert("ssid".into(), json!(s));
    }
    if let Some(b) = &l.bssid {
        o.insert("bssid".into(), json!(mac_to_string(b)));
    }
    if let Some(c) = l.channel {
        o.insert("channel".into(), json!(c));
    }
    if let Some(c) = l.ds_channel {
        o.insert("tx_channel".into(), json!(c));
    }
    if let Some(r) = l.rate_kbps {
        o.insert("rate_kbps".into(), json!(r));
    }
    o.insert("fcs".into(), json!(if l.fcs_checked { "ok" } else { "not_captured" }));
    if let Some(u) = l.rssi_unit {
        o.insert("rssi_unit".into(), json!(u));
    }
    Value::Object(o)
}

/// Remote ID straight from SDR IQ: an 802.11b DSSS receiver feeding a
/// [`RidWifiDecoder`]. The capture must be centred on the Wi-Fi channel
/// with at least 11 MS/s (20 MS/s recommended).
pub struct RidWifiSdrDecoder {
    rx: DsssReceiver,
    /// OFDM (802.11a/g) receiver, run beside the DSSS one when the
    /// capture is at its 20 MS/s. Loopback-validated only so far.
    ofdm: Option<xng_wifi_ofdm::OfdmReceiver>,
    decoder: RidWifiDecoder,
    level_dbfs: f32,
    sample_rate: f64,
    /// Wall-clock time of sample zero; frame times for repeat suppression
    /// run on the sample clock so a recording decoded faster than real
    /// time is treated exactly as it was on air.
    epoch: DateTime<Utc>,
}

impl RidWifiSdrDecoder {
    pub fn new(sample_rate: f64) -> Result<Self, String> {
        Ok(Self {
            rx: DsssReceiver::new(sample_rate)?,
            ofdm: ((sample_rate - xng_wifi_ofdm::SAMPLE_RATE).abs() < 1.0)
                .then(xng_wifi_ofdm::OfdmReceiver::new),
            decoder: RidWifiDecoder::new(),
            level_dbfs: f32::NEG_INFINITY,
            sample_rate,
            epoch: Utc::now(),
        })
    }

    /// Channel level over the last processed block, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.level_dbfs
    }

    pub fn stats(&self) -> (DsssStats, Stats) {
        (self.rx.stats(), self.decoder.stats())
    }

    /// See [`RidWifiDecoder::set_dedup`].
    pub fn set_dedup(&mut self, window: Option<Duration>) {
        self.decoder.set_dedup(window);
    }

    /// Process a block of IQ centred on `frequency_hz`. Returns the
    /// messages plus (802.11 frames demodulated, frames with a good FCS).
    pub fn process(
        &mut self,
        iq: &[Complex<f32>],
        frequency_hz: u64,
        source: &Provenance,
    ) -> (Vec<Message>, u64, u64) {
        self.rx.set_frequency(frequency_hz);
        let frames = self.rx.process(iq);
        self.level_dbfs = self.rx.take_level_dbfs();
        let mut out = Vec::new();
        let (mut seen, mut ok) = (0, 0);
        let now = Utc::now();
        for mut f in frames {
            seen += 1;
            let micros = (f.sample_index as f64 / self.sample_rate * 1e6) as i64;
            f.frame.timestamp = self.epoch + Duration::microseconds(micros);
            if f.frame.fcs_ok == Some(true) {
                ok += 1;
            }
            let mut msgs = self.decoder.handle_frame(&f.frame, Some(f.level_dbfs), source);
            for m in &mut msgs {
                m.timestamp = now;
                m.signal.freq_skew_hz = Some(f.cfo_hz);
                if let MessageBody::Drone { details: Value::Object(d), .. } = &mut m.body {
                    if let Some(Value::Object(l)) = d.get_mut("link") {
                        l.insert("phy".into(), json!("dsss"));
                        l.insert("short_preamble".into(), json!(f.short_preamble));
                    }
                }
            }
            out.extend(msgs);
        }
        if let Some(rx) = &mut self.ofdm {
            for f in rx.process(iq) {
                seen += 1;
                if !f.fcs_ok {
                    continue;
                }
                ok += 1;
                let mut frame = WifiFrame::bare(f.psdu[..f.psdu.len() - 4].to_vec());
                let micros = (f.sample_index as f64 / self.sample_rate * 1e6) as i64;
                frame.timestamp = self.epoch + Duration::microseconds(micros);
                frame.frequency_hz = Some(frequency_hz);
                frame.channel = xng_wifi::channels::mhz_to_channel((frequency_hz / 1_000_000) as u32);
                frame.rate_kbps = Some(f.rate_kbps);
                frame.fcs_ok = Some(true);
                let mut msgs = self.decoder.handle_frame(&frame, Some(f.level_dbfs), source);
                for m in &mut msgs {
                    m.timestamp = now;
                    m.signal.freq_skew_hz = Some(f.cfo_hz);
                    if let MessageBody::Drone { details: Value::Object(d), .. } = &mut m.body {
                        if let Some(Value::Object(l)) = d.get_mut("link") {
                            l.insert("phy".into(), json!("ofdm"));
                        }
                    }
                }
                out.extend(msgs);
            }
        }
        (out, seen, ok)
    }
}
