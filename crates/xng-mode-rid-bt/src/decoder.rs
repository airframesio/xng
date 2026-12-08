//! Advertisements to normalized xng messages: the Bluetooth receiver in
//! front of the shared Open Drone ID message layer (`xng-odid`).

use crate::adv::{format_addr, Advertisement, Origin};
use crate::receiver::{ReceiverStats, RidBtFrame, RidBtReceiver, Transport};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use xng_types::{Message, MessageBody, Mode, Provenance};

/// Decodes Remote ID from a stream of advertisements.
#[derive(Debug, Default)]
pub struct RidBtDecoder {
    receiver: RidBtReceiver,
    tracker: xng_odid::Tracker,
    /// Frames that passed the Bluetooth layer but did not decode as Open
    /// Drone ID (for example a message pack that announces no messages).
    pub undecodable: u64,
}

fn odid_transport(t: Transport) -> xng_odid::Transport {
    match t {
        Transport::Bt4Legacy => xng_odid::Transport::BtLegacy,
        Transport::Bt5LongRange | Transport::Bt5Extended => xng_odid::Transport::BtLongRange,
    }
}

fn frame_time(frame: &RidBtFrame, now: DateTime<Utc>) -> DateTime<Utc> {
    frame
        .time
        .filter(|t| t.is_finite() && *t > 0.0)
        .and_then(|t| Utc.timestamp_opt(t.floor() as i64, (t.fract() * 1e9) as u32).single())
        .unwrap_or(now)
}

impl RidBtDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> ReceiverStats {
        self.receiver.stats
    }

    /// Offer one advertisement. `now` stamps frames from sources without
    /// their own clock.
    pub fn push(&mut self, adv: &Advertisement, now: DateTime<Utc>, source: &Provenance) -> Option<Message> {
        let frame = self.receiver.push(adv)?;
        self.decode(&frame, now, source)
    }

    /// Run only the Bluetooth layer on an advertisement (see [`Self::decode`]).
    pub fn receiver_push(&mut self, adv: &Advertisement) -> Option<RidBtFrame> {
        self.receiver.push(adv)
    }

    /// Decode a frame the receiver accepted.
    pub fn decode(&mut self, frame: &RidBtFrame, now: DateTime<Utc>, source: &Provenance) -> Option<Message> {
        let odid = match xng_odid::Frame::parse(
            odid_transport(frame.transport),
            frame.sender,
            Some(frame.counter),
            &frame.payload,
        ) {
            Ok(f) => f,
            Err(_) => {
                self.undecodable += 1;
                return None;
            }
        };
        let time = frame_time(frame, now);
        let state = self.tracker.update(&odid, time);
        let mut msg = xng_odid::to_message(
            Mode::RidBt,
            &odid,
            &state,
            time,
            frame.frequency_hz().unwrap_or(0),
            frame.rssi_dbm,
            Some(frame.payload.clone()),
            source.clone(),
        );
        if let MessageBody::Drone { details: Value::Object(d), .. } = &mut msg.body {
            // An extended advertisement on an uncoded PHY is not "long range".
            d.insert("transport".into(), json!(frame.transport.as_str()));
            d.insert("link".into(), link_details(frame));
        }
        Some(msg)
    }
}

/// The Bluetooth bearer facts for the common drone schema's `link` object.
fn link_details(frame: &RidBtFrame) -> Value {
    let mut l = serde_json::Map::new();
    l.insert("bearer".into(), json!("bluetooth"));
    l.insert(
        "advertising".into(),
        json!(if frame.transport == Transport::Bt4Legacy { "legacy" } else { "extended" }),
    );
    l.insert("phy".into(), json!(frame.phy.as_str()));
    if let Some(ch) = frame.channel {
        l.insert("channel".into(), json!(ch));
    }
    if let Some(a) = &frame.sender {
        l.insert("address".into(), json!(format_addr(a)));
        l.insert("address_type".into(), json!(address_type(a, frame.sender_random)));
    }
    l.insert(
        "source".into(),
        json!(match frame.origin {
            Origin::LinkLayer => "link_layer",
            Origin::Hci => "hci",
        }),
    );
    l.insert("counter".into(), json!(frame.counter));
    l.insert("missed".into(), json!(frame.missed));
    Value::Object(l)
}

/// Bluetooth device address sub-type (Core Vol 6 Part B §1.3): the two most
/// significant bits of a random address say which kind it is.
pub fn address_type(addr: &[u8; 6], random: bool) -> &'static str {
    if !random {
        return "public";
    }
    match addr[0] >> 6 {
        0b11 => "random_static",
        0b01 => "random_resolvable",
        0b00 => "random_non_resolvable",
        _ => "random",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_types() {
        assert_eq!(address_type(&[0xE0, 0, 0, 0, 0, 0], true), "random_static");
        assert_eq!(address_type(&[0x40, 0, 0, 0, 0, 0], true), "random_resolvable");
        assert_eq!(address_type(&[0x02, 0, 0, 0, 0, 0], true), "random_non_resolvable");
        assert_eq!(address_type(&[0xE0, 0, 0, 0, 0, 0], false), "public");
    }
}
