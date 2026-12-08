//! The Remote ID receiver proper: advertisements in, Remote ID frames out.
//! It picks the ASTM service data out of each advertisement, drops what a
//! receiver must not act on (bad CRC, the same advertising event heard on a
//! second channel) and keeps the per-transmitter counters that say how much
//! was missed.

use crate::ad::{find_remote_id, RidAdError};
use crate::adv::{Advertisement, Origin, Phy};
use serde::Serialize;
use std::collections::HashMap;

/// Which Bluetooth transport of ASTM F3411 a frame arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// Bluetooth 4 legacy advertising: one message per advertisement.
    Bt4Legacy,
    /// Bluetooth 5 extended advertising on the LE Coded PHY ("long range").
    Bt5LongRange,
    /// Bluetooth 5 extended advertising on an uncoded PHY. Not a transport
    /// F3411 names, but some transmitters send packs this way.
    Bt5Extended,
}

impl Transport {
    pub fn as_str(&self) -> &'static str {
        match self {
            Transport::Bt4Legacy => "bt_legacy",
            Transport::Bt5LongRange => "bt_long_range",
            Transport::Bt5Extended => "bt_extended",
        }
    }
}

/// One accepted Remote ID broadcast.
#[derive(Debug, Clone, PartialEq)]
pub struct RidBtFrame {
    pub time: Option<f64>,
    /// Advertiser address, most significant byte first.
    pub sender: Option<[u8; 6]>,
    pub sender_random: bool,
    pub transport: Transport,
    pub phy: Phy,
    pub channel: Option<u8>,
    pub rssi_dbm: Option<f32>,
    pub origin: Origin,
    /// The transport's message counter.
    pub counter: u8,
    /// Broadcasts from this transmitter that the counter says were sent but
    /// not received since the previous accepted frame. A lower bound on
    /// Bluetooth 4, where it takes a few frames to learn how a transmitter
    /// counts.
    pub missed: u32,
    /// One 25-byte Open Drone ID message, or a message pack.
    pub payload: Vec<u8>,
}

impl RidBtFrame {
    pub fn frequency_hz(&self) -> Option<u64> {
        self.channel.and_then(crate::adv::channel_frequency_hz)
    }
}

/// Running totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ReceiverStats {
    /// Advertisements offered to the receiver.
    pub advertisements: u64,
    /// Remote ID frames accepted.
    pub frames: u64,
    /// Remote ID advertisements dropped for a bad CRC. Counted only when the
    /// damaged data still shows the ASTM service data header.
    pub crc_bad: u64,
    /// The same advertising event heard again on another channel.
    pub duplicates: u64,
    /// ASTM service data with an unknown application code.
    pub unknown_app: u64,
    /// ASTM service data too short to hold a message.
    pub truncated: u64,
    /// Broadcasts the counters say were missed.
    pub missed: u64,
}

/// A legacy advertising event visits channels 37, 38 and 39 within a few
/// milliseconds, and the shortest advertising interval is 20 ms, so the same
/// frame seen again inside this window is the same event on another channel.
const DUPLICATE_WINDOW_S: f64 = 0.015;
/// After this long without a frame the counter history is no evidence of loss.
const COUNTER_MEMORY_S: f64 = 10.0;
/// Cross-type single steps in a row that mark a shared legacy counter.
const SHARED_COUNTER_EVIDENCE: u8 = 3;
/// Transmitters remembered before the oldest are forgotten.
const MAX_SENDERS: usize = 4096;

#[derive(Debug, Clone)]
struct Stream {
    counter: u8,
    time: Option<f64>,
    payload: Vec<u8>,
}

#[derive(Debug, Default)]
struct Sender {
    /// Last frame per message type (0xFF = message pack / extended).
    by_type: HashMap<u8, Stream>,
    /// Counter and message type of the last frame of any type.
    last_counter: Option<(u8, Option<f64>, u8)>,
    /// Consecutive frames of differing types whose counters stepped by one:
    /// evidence that this transmitter runs one counter across all types.
    shared_streak: u8,
    last_seen: Option<f64>,
}

/// Turns [`Advertisement`]s into [`RidBtFrame`]s.
#[derive(Debug, Default)]
pub struct RidBtReceiver {
    senders: HashMap<(Option<[u8; 6]>, bool), Sender>,
    pub stats: ReceiverStats,
    /// Accept frames whose CRC was bad (never do this for a live map; it is
    /// for studying a capture).
    pub accept_bad_crc: bool,
}

fn gap(prev: u8, prev_time: Option<f64>, now: u8, now_time: Option<f64>) -> Option<u32> {
    if let (Some(a), Some(b)) = (prev_time, now_time) {
        if !(0.0..=COUNTER_MEMORY_S).contains(&(b - a)) {
            return None;
        }
    }
    let d = now.wrapping_sub(prev);
    // A step backwards (or a restart) is not loss.
    (1..128).contains(&d).then(|| d as u32 - 1)
}

impl RidBtReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Offer one advertisement. Returns the Remote ID frame it carries, if it
    /// carries one that should be acted on.
    pub fn push(&mut self, adv: &Advertisement) -> Option<RidBtFrame> {
        self.stats.advertisements += 1;
        let rid = match find_remote_id(&adv.adv_data) {
            Ok(Some(r)) => r,
            Ok(None) => return None,
            Err(e) => {
                if !adv.crc_ok {
                    self.stats.crc_bad += 1;
                } else {
                    match e {
                        RidAdError::UnknownAppCode(_) => self.stats.unknown_app += 1,
                        RidAdError::Truncated { .. } => self.stats.truncated += 1,
                    }
                }
                return None;
            }
        };
        if !adv.crc_ok && !self.accept_bad_crc {
            self.stats.crc_bad += 1;
            return None;
        }

        let transport = if adv.legacy {
            Transport::Bt4Legacy
        } else if adv.phy.is_coded() {
            Transport::Bt5LongRange
        } else {
            Transport::Bt5Extended
        };
        // Legacy transmitters count per message type or across all types,
        // depending on the implementation; packs have one counter.
        let stream_key = if adv.legacy { rid.message_type().unwrap_or(0xFE) } else { 0xFF };

        if self.senders.len() >= MAX_SENDERS {
            self.forget_oldest();
        }
        let sender = self.senders.entry((adv.sender, adv.sender_random)).or_default();

        // Legacy transmitters either count per message type or run one
        // counter across all types. Three frames of differing types in a row
        // that step by one settle it for this transmitter.
        let overall = sender.last_counter.and_then(|(c, t, ty)| {
            let d = rid.counter.wrapping_sub(c);
            if ty != stream_key {
                match d {
                    1 => sender.shared_streak = sender.shared_streak.saturating_add(1),
                    0 | 128..=255 => sender.shared_streak = 0,
                    _ => {}
                }
            }
            gap(c, t, rid.counter, adv.time)
        });
        let shared = sender.shared_streak >= SHARED_COUNTER_EVIDENCE;

        let mut missed = 0;
        if let Some(prev) = sender.by_type.get(&stream_key) {
            let same = prev.counter == rid.counter && prev.payload == rid.payload;
            if same && adv.origin == Origin::LinkLayer {
                if let (Some(a), Some(b)) = (prev.time, adv.time) {
                    if (0.0..DUPLICATE_WINDOW_S).contains(&(b - a)) {
                        self.stats.duplicates += 1;
                        return None;
                    }
                }
            }
            let by_type = gap(prev.counter, prev.time, rid.counter, adv.time);
            missed = match (by_type, overall) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, _) => 0,
            };
        }
        if shared {
            missed = overall.unwrap_or(0);
        }
        sender.by_type.insert(
            stream_key,
            Stream { counter: rid.counter, time: adv.time, payload: rid.payload.to_vec() },
        );
        sender.last_counter = Some((rid.counter, adv.time, stream_key));
        sender.last_seen = adv.time.or(sender.last_seen);

        self.stats.frames += 1;
        self.stats.missed += missed as u64;
        Some(RidBtFrame {
            time: adv.time,
            sender: adv.sender,
            sender_random: adv.sender_random,
            transport,
            phy: adv.phy,
            channel: adv.channel,
            rssi_dbm: adv.rssi_dbm,
            origin: adv.origin,
            counter: rid.counter,
            missed,
            payload: rid.payload.to_vec(),
        })
    }

    fn forget_oldest(&mut self) {
        let oldest = self
            .senders
            .iter()
            .min_by(|a, b| {
                let (x, y) = (a.1.last_seen.unwrap_or(f64::MIN), b.1.last_seen.unwrap_or(f64::MIN));
                x.total_cmp(&y)
            })
            .map(|(k, _)| *k);
        if let Some(k) = oldest {
            self.senders.remove(&k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adv(time: f64, legacy: bool, counter: u8, first: u8, channel: u8) -> Advertisement {
        let mut payload = vec![first];
        payload.resize(25, 0);
        let mut d = vec![(5 + payload.len()) as u8, 0x16, 0xFA, 0xFF, 0x0D, counter];
        d.extend(payload);
        Advertisement {
            time: Some(time),
            sender: Some([1, 2, 3, 4, 5, 6]),
            sender_random: true,
            legacy,
            phy: if legacy { Phy::Le1M } else { Phy::CodedS8 },
            channel: Some(channel),
            rssi_dbm: Some(-70.0),
            crc_ok: true,
            adi: None,
            origin: Origin::LinkLayer,
            adv_data: d,
        }
    }

    #[test]
    fn one_event_on_three_channels_is_one_frame() {
        let mut rx = RidBtReceiver::new();
        assert!(rx.push(&adv(10.000, true, 5, 0x12, 37)).is_some());
        assert!(rx.push(&adv(10.001, true, 5, 0x12, 38)).is_none());
        assert!(rx.push(&adv(10.002, true, 5, 0x12, 39)).is_none());
        // The next advertising event repeats the same message: a new frame.
        assert!(rx.push(&adv(10.100, true, 5, 0x12, 37)).is_some());
        assert_eq!(rx.stats.frames, 2);
        assert_eq!(rx.stats.duplicates, 2);
        assert_eq!(rx.stats.missed, 0);
    }

    #[test]
    fn host_reports_are_never_treated_as_duplicates() {
        let mut rx = RidBtReceiver::new();
        let mut a = adv(1.0, true, 1, 0x02, 37);
        a.origin = Origin::Hci;
        assert!(rx.push(&a).is_some());
        assert!(rx.push(&a).is_some());
    }

    #[test]
    fn pack_counter_gaps_count_as_missed() {
        let mut rx = RidBtReceiver::new();
        assert_eq!(rx.push(&adv(1.0, false, 254, 0xF0, 3)).unwrap().missed, 0);
        assert_eq!(rx.push(&adv(1.3, false, 255, 0xF0, 3)).unwrap().missed, 0);
        // 0 and 1 lost across the wrap.
        let f = rx.push(&adv(2.2, false, 2, 0xF0, 3)).unwrap();
        assert_eq!(f.missed, 2);
        assert_eq!(f.transport, Transport::Bt5LongRange);
        // A long silence is not evidence of loss; nor is a counter restart.
        assert_eq!(rx.push(&adv(60.0, false, 90, 0xF0, 3)).unwrap().missed, 0);
        assert_eq!(rx.push(&adv(60.3, false, 0, 0xF0, 3)).unwrap().missed, 0);
        assert_eq!(rx.stats.missed, 2);
    }

    #[test]
    fn legacy_counters_work_per_type_or_shared() {
        // Per-type counters: each type steps by one on its own.
        let mut rx = RidBtReceiver::new();
        for (i, (c, ty)) in [(7, 0x02), (40, 0x12), (8, 0x02), (41, 0x12), (10, 0x02)].iter().enumerate() {
            let f = rx.push(&adv(i as f64 * 0.1, true, *c, *ty, 37)).unwrap();
            assert_eq!(f.missed, if i == 4 { 1 } else { 0 }, "frame {i}");
        }
        // One counter shared by all types.
        let mut rx = RidBtReceiver::new();
        for (i, (c, ty)) in [(1, 0x02), (2, 0x12), (3, 0x42), (4, 0x02), (5, 0x12), (8, 0x42)].iter().enumerate() {
            let f = rx.push(&adv(i as f64 * 0.1, true, *c, *ty, 37)).unwrap();
            assert_eq!(f.missed, if i == 5 { 2 } else { 0 }, "frame {i}");
        }
    }

    #[test]
    fn bad_crc_is_counted_and_dropped() {
        let mut rx = RidBtReceiver::new();
        let mut a = adv(1.0, false, 1, 0xF0, 3);
        a.crc_ok = false;
        assert!(rx.push(&a).is_none());
        assert_eq!(rx.stats.crc_bad, 1);
        rx.accept_bad_crc = true;
        assert!(rx.push(&a).is_some());
    }

    #[test]
    fn uncoded_extended_is_its_own_transport() {
        let mut rx = RidBtReceiver::new();
        let mut a = adv(1.0, false, 1, 0xF0, 3);
        a.phy = Phy::Le1M;
        assert_eq!(rx.push(&a).unwrap().transport, Transport::Bt5Extended);
    }

    #[test]
    fn rejects_are_counted_by_reason() {
        let mut rx = RidBtReceiver::new();
        let mut a = adv(1.0, true, 1, 0x02, 37);
        a.adv_data[4] = 0x0C;
        assert!(rx.push(&a).is_none());
        a.adv_data = vec![0x06, 0x16, 0xFA, 0xFF, 0x0D, 0x01, 0x00];
        assert!(rx.push(&a).is_none());
        a.adv_data = vec![0x02, 0x01, 0x06];
        assert!(rx.push(&a).is_none());
        assert_eq!((rx.stats.unknown_app, rx.stats.truncated, rx.stats.frames), (1, 1, 0));
    }
}
