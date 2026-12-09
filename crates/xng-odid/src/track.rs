//! Per-transmitter aggregation.
//!
//! A drone's identity, position and operator arrive in separate messages
//! (and on Bluetooth legacy in separate advertisements), and a signature is
//! split over up to 16 pages. [`Tracker`] folds them into one
//! [`DroneState`] per transmitter.

use crate::fields::*;
use crate::{Frame, OdidMessage, Transport, EPOCH_2019_UNIX_S};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, HashMap};

/// Most distinct Basic IDs kept per transmitter (the standard allows one
/// per ID type).
const MAX_BASIC_IDS: usize = 5;

/// A reassembled authentication payload.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AuthData {
    pub auth_type: AuthType,
    /// Signing time, seconds since 2019-01-01T00:00:00Z.
    pub timestamp: u32,
    /// ISO-8601 form of `timestamp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// Declared total length, bytes.
    pub length: u8,
    /// Pages received / pages expected.
    pub pages_received: u8,
    pub pages_expected: u8,
    /// True when every page has arrived; `data` is then the whole payload.
    pub complete: bool,
    /// The payload, cut to `length`, when complete.
    #[serde(skip)]
    pub data: Vec<u8>,
}

/// Everything known about one transmitter.
#[derive(Debug, Clone, PartialEq)]
pub struct DroneState {
    pub transport: Transport,
    pub sender: Option<[u8; 6]>,
    /// One entry per ID type, most recent wins.
    pub basic_ids: Vec<BasicId>,
    pub location: Option<Location>,
    /// When `location` was received.
    pub location_at: Option<DateTime<Utc>>,
    /// The last reported position (lat, lon) and when it was received.
    pub last_fix: Option<((f64, f64), DateTime<Utc>)>,
    pub self_id: Option<SelfId>,
    pub system: Option<System>,
    pub operator_id: Option<OperatorId>,
    /// Authentication pages of the current signature, by page number.
    pub auth_pages: BTreeMap<u8, AuthPage>,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    /// Frames folded in.
    pub frames: u64,
    pub last_counter: Option<u8>,
    /// Signs that the broadcast does not describe a real flight; see
    /// [`Anomaly`]. Sticky for the life of the track.
    pub anomalies: Vec<Anomaly>,
}

/// A way a broadcast contradicts itself. Remote ID is unauthenticated in
/// practice, and spoofed or misconfigured transmitters exist; none of these
/// proves a spoof, each is a reason to look twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Anomaly {
    /// Two consecutive positions are further apart than any aircraft this
    /// standard can describe could fly in the time between them.
    PositionJump,
    /// The operator is reported further from the aircraft than a Remote ID
    /// broadcast link could plausibly span.
    OperatorFar,
    /// A frame broke the standard's content rules: more than one Location,
    /// Self-ID, System or Operator ID in a pack, or an Authentication page 0
    /// whose last-page index or length cannot be right. The reference
    /// decoder rejects such packs; xng-odid decodes them and says so.
    MalformedFrame,
}

/// Whether a frame breaks the content rules the reference decoder enforces.
fn malformed(frame: &Frame) -> bool {
    let count = |name: &str| frame.messages.iter().filter(|m| m.type_name() == name).count();
    ["location", "self_id", "system", "operator_id"].iter().any(|t| count(t) > 1)
        || frame.messages.iter().any(|m| match m {
            OdidMessage::Auth(AuthPage { last_page: Some(last), length: Some(len), .. }) => {
                *last > 15 || *len as usize > 17 + 23 * *last as usize
            }
            _ => false,
        })
}

/// The fastest ground speed a Location message can encode, m/s.
const MAX_ENCODABLE_SPEED_MPS: f64 = 254.25;
/// Shortest gap between fixes worth judging; below it reception jitter
/// dominates the implied speed.
const MIN_JUMP_INTERVAL_S: f64 = 0.5;
/// Position error allowance when judging a jump, m.
const JUMP_SLACK_M: f64 = 200.0;
/// Operator-to-aircraft distance treated as implausible, m.
const OPERATOR_FAR_M: f64 = 50_000.0;

/// Great-circle distance, m (haversine, mean Earth radius).
fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let (dla, dlo) = (la2 - la1, (b.1 - a.1).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * 6_371_008.8 * h.sqrt().asin()
}

impl DroneState {
    fn new(frame: &Frame, now: DateTime<Utc>) -> Self {
        Self {
            transport: frame.transport,
            sender: frame.sender,
            basic_ids: Vec::new(),
            location: None,
            location_at: None,
            last_fix: None,
            self_id: None,
            system: None,
            operator_id: None,
            auth_pages: BTreeMap::new(),
            first_seen: now,
            last_seen: now,
            frames: 0,
            last_counter: None,
            anomalies: Vec::new(),
        }
    }

    fn basic(&self, t: IdType) -> Option<&BasicId> {
        self.basic_ids.iter().find(|b| b.id_type == t && !b.id.is_empty())
    }

    /// The best identifier of the aircraft: serial number, else CAA
    /// registration, else UTM UUID, else session ID, else an untyped ID.
    pub fn uas_id(&self) -> Option<&str> {
        // Some transmitters send an identifier with the ID type left at
        // "none"; it still identifies them, so it is the last resort.
        [IdType::SerialNumber, IdType::CaaRegistration, IdType::UtmUuid, IdType::SpecificSession, IdType::None]
            .into_iter()
            .find_map(|t| self.basic(t))
            .map(|b| b.id.as_str())
    }

    /// The ANSI/CTA-2063-A serial number, when one was broadcast.
    pub fn serial(&self) -> Option<&str> {
        self.basic(IdType::SerialNumber).map(|b| b.id.as_str())
    }

    /// Aircraft category from any Basic ID that declares one.
    pub fn ua_type(&self) -> Option<UaType> {
        self.basic_ids.iter().map(|b| b.ua_type).find(|t| *t != UaType::None)
    }

    /// The authentication payload as far as its pages have arrived.
    pub fn auth(&self) -> Option<AuthData> {
        let p0 = self.auth_pages.get(&0)?;
        let last = p0.last_page?.min(15);
        let length = p0.length?;
        let timestamp = p0.timestamp?;
        let received = (0..=last).filter(|p| self.auth_pages.contains_key(p)).count() as u8;
        let mut data = Vec::new();
        if received == last + 1 {
            for p in 0..=last {
                data.extend_from_slice(&self.auth_pages[&p].data);
            }
        }
        // Complete only when the pages really hold the declared length; a
        // header that promises more than its pages carry never completes.
        let complete = p0.last_page.is_some_and(|l| l <= 15) && received == last + 1 && data.len() >= length as usize;
        if complete {
            data.truncate(length as usize);
        } else {
            data.clear();
        }
        Some(AuthData {
            auth_type: p0.auth_type,
            timestamp,
            time: DateTime::from_timestamp(EPOCH_2019_UNIX_S + timestamp as i64, 0)
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            length,
            pages_received: received,
            pages_expected: last + 1,
            complete,
            data,
        })
    }

    fn flag(&mut self, a: Anomaly) {
        if !self.anomalies.contains(&a) {
            self.anomalies.push(a);
        }
    }

    fn check_operator_distance(&mut self) {
        let aircraft = self.location.as_ref().and_then(|l| l.lat.zip(l.lon));
        let operator = self.system.as_ref().and_then(|s| s.operator_lat.zip(s.operator_lon));
        if let (Some(a), Some(o)) = (aircraft, operator) {
            if distance_m(a, o) > OPERATOR_FAR_M {
                self.flag(Anomaly::OperatorFar);
            }
        }
    }

    fn fold(&mut self, msg: &OdidMessage, now: DateTime<Utc>) {
        match msg {
            OdidMessage::BasicId(b) => {
                if let Some(slot) = self.basic_ids.iter_mut().find(|x| x.id_type == b.id_type) {
                    *slot = b.clone();
                } else if self.basic_ids.len() < MAX_BASIC_IDS {
                    self.basic_ids.push(b.clone());
                }
            }
            OdidMessage::Location(l) => {
                // Judged against the last message that had a position, so a
                // position-less message in between does not hide a jump.
                if let Some(new) = l.lat.zip(l.lon) {
                    if let Some((old, at)) = self.last_fix {
                        let dt = now.signed_duration_since(at).num_milliseconds() as f64 / 1000.0;
                        if dt >= MIN_JUMP_INTERVAL_S && distance_m(old, new) > MAX_ENCODABLE_SPEED_MPS * dt + JUMP_SLACK_M {
                            self.flag(Anomaly::PositionJump);
                        }
                    }
                    self.last_fix = Some((new, now));
                }
                self.location_at = Some(now);
                self.location = Some(l.clone());
                self.check_operator_distance();
            }
            OdidMessage::SelfId(s) => self.self_id = Some(s.clone()),
            OdidMessage::System(s) => {
                self.system = Some(s.clone());
                self.check_operator_distance();
            }
            OdidMessage::OperatorId(o) => self.operator_id = Some(o.clone()),
            OdidMessage::Auth(a) => {
                // A page that differs from the stored page of its number
                // starts a new signature: pages of the old one must not be
                // mixed in. Pages of another auth type are a different
                // payload too.
                let other_type = self.auth_pages.values().any(|p| p.auth_type != a.auth_type);
                let restart = other_type || self.auth_pages.get(&a.page).is_some_and(|have| have != a);
                if restart {
                    self.auth_pages.clear();
                }
                self.auth_pages.insert(a.page, a.clone());
            }
        }
    }
}

/// Aggregates frames by transmitter.
#[derive(Debug)]
pub struct Tracker {
    drones: HashMap<String, DroneState>,
    ttl: Duration,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new(Duration::seconds(300))
    }
}

impl Tracker {
    /// A tracker that forgets a transmitter not heard for `ttl`.
    pub fn new(ttl: Duration) -> Self {
        Self { drones: HashMap::new(), ttl }
    }

    /// Fold a frame into its transmitter's state and return a snapshot.
    ///
    /// Frames are keyed by sender address. A frame without one is keyed by
    /// the identifier it carries, so address-less inputs still aggregate
    /// when they are message packs. A frame with neither cannot be told
    /// apart from another transmitter's, so it is not aggregated at all:
    /// its state is built from that frame alone and not kept.
    pub fn update(&mut self, frame: &Frame, now: DateTime<Utc>) -> DroneState {
        self.expire(now);
        let mut alone = DroneState::new(frame, now);
        let key = frame.sender_str().or_else(|| {
            frame.messages.iter().for_each(|m| alone.fold(m, now));
            alone.uas_id().map(|id| format!("id:{id}"))
        });
        let Some(key) = key else {
            alone.frames = 1;
            alone.last_counter = frame.counter;
            if malformed(frame) {
                alone.flag(Anomaly::MalformedFrame);
            }
            return alone;
        };
        let state = self.drones.entry(key).or_insert_with(|| DroneState::new(frame, now));
        state.transport = frame.transport;
        state.last_seen = now;
        state.frames += 1;
        if frame.counter.is_some() {
            state.last_counter = frame.counter;
        }
        if malformed(frame) {
            state.flag(Anomaly::MalformedFrame);
        }
        for m in &frame.messages {
            state.fold(m, now);
        }
        state.clone()
    }

    /// Drop transmitters not heard within the time to live.
    pub fn expire(&mut self, now: DateTime<Utc>) {
        let ttl = self.ttl;
        // Either direction: a replay that jumps back in time must not keep
        // state from the capture it left.
        self.drones.retain(|_, s| now.signed_duration_since(s.last_seen).abs() <= ttl);
    }

    /// Transmitters currently tracked.
    pub fn drones(&self) -> impl Iterator<Item = &DroneState> {
        self.drones.values()
    }

    pub fn len(&self) -> usize {
        self.drones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.drones.is_empty()
    }
}
