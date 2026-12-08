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
}

impl DroneState {
    fn new(frame: &Frame, now: DateTime<Utc>) -> Self {
        Self {
            transport: frame.transport,
            sender: frame.sender,
            basic_ids: Vec::new(),
            location: None,
            location_at: None,
            self_id: None,
            system: None,
            operator_id: None,
            auth_pages: BTreeMap::new(),
            first_seen: now,
            last_seen: now,
            frames: 0,
            last_counter: None,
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
        let complete = received == last + 1;
        let mut data = Vec::new();
        if complete {
            for p in 0..=last {
                data.extend_from_slice(&self.auth_pages[&p].data);
            }
            data.truncate(length as usize);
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
                self.location = Some(l.clone());
                self.location_at = Some(now);
            }
            OdidMessage::SelfId(s) => self.self_id = Some(s.clone()),
            OdidMessage::System(s) => self.system = Some(s.clone()),
            OdidMessage::OperatorId(o) => self.operator_id = Some(o.clone()),
            OdidMessage::Auth(a) => {
                // A page 0 that differs from the stored one starts a new
                // signature: pages of the old one must not be mixed in.
                // Pages of another auth type are a different payload too.
                let restart = match self.auth_pages.get(&0) {
                    Some(p0) if a.page == 0 => p0 != a,
                    Some(p0) => p0.auth_type != a.auth_type,
                    None => self.auth_pages.values().any(|p| p.auth_type != a.auth_type),
                };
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
    /// when they are message packs.
    pub fn update(&mut self, frame: &Frame, now: DateTime<Utc>) -> DroneState {
        self.expire(now);
        let key = frame.sender_str().unwrap_or_else(|| {
            let mut probe = DroneState::new(frame, now);
            frame.messages.iter().for_each(|m| probe.fold(m, now));
            probe.uas_id().map(|id| format!("id:{id}")).unwrap_or_else(|| "unknown".into())
        });
        let state = self.drones.entry(key).or_insert_with(|| DroneState::new(frame, now));
        state.transport = frame.transport;
        state.last_seen = now;
        state.frames += 1;
        if frame.counter.is_some() {
            state.last_counter = frame.counter;
        }
        for m in &frame.messages {
            state.fold(m, now);
        }
        state.clone()
    }

    /// Drop transmitters not heard within the time to live.
    pub fn expire(&mut self, now: DateTime<Utc>) {
        let ttl = self.ttl;
        self.drones.retain(|_, s| now.signed_duration_since(s.last_seen) <= ttl);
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
