//! Finding Remote ID in 802.11 frames.

use alloc::vec::Vec;
use xng_mode_rid_nan as nan;
use xng_mode_rid_wifi::beacon::{self, Payload};
use xng_mode_rid_wifi::france::FrenchBeacon;
use xng_odid::Transport;

/// The Open Drone ID bytes of one received frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteId {
    pub transport: Transport,
    pub sender: [u8; 6],
    /// The transport's message counter.
    pub counter: u8,
    /// One message or a message pack.
    pub messages: Vec<u8>,
}

/// What a Wi-Fi frame can carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    RemoteId(RemoteId),
    /// The French national beacon: its sender and fields.
    France([u8; 6], Vec<u8>),
    /// A whole beacon or probe response without Remote ID, from an access
    /// point that looks like a drone.
    Maker([u8; 6], Vec<u8>),
}

/// A beacon whose network name or address belongs to a drone maker, by xng's
/// own table; xng says which.
pub fn maker(mpdu: &[u8]) -> Option<Found> {
    let ies = xng_wifi::beacon_ies(mpdu)?;
    let sender = xng_wifi::parse_mac(mpdu)?.addr3;
    crate::drone_maker::identify(xng_wifi::ssid(ies).as_deref(), &sender)?;
    Some(Found::Maker(sender, mpdu.into()))
}

/// Every Remote ID payload in an MPDU (from Frame Control, FCS checked
/// and removed): beacon and probe response elements, and Wi-Fi NAN. Payloads
/// that xng could not decode are left out. Allocates only when a frame
/// carries something to look at, so it can run on all received traffic.
pub fn remote_id(mpdu: &[u8]) -> Vec<Found> {
    let mut out: Vec<Found> = beacon::extract_mpdu(mpdu)
        .into_iter()
        .map(|b| match b.payload {
            Payload::Odid { counter, messages } => {
                Found::RemoteId(RemoteId { transport: Transport::WifiBeacon, sender: b.sender, counter, messages })
            }
            Payload::France(fields) => Found::France(b.sender, fields),
        })
        .collect();
    if xng_wifi::mgmt_body(mpdu).is_some_and(nan::is_nan_sdf_body) {
        if let Ok((hdr, frame)) = nan::parse_mpdu(mpdu) {
            out.extend(frame.remote_id().map(|r| {
                Found::RemoteId(RemoteId {
                    transport: Transport::WifiNan,
                    sender: hdr.addr2,
                    counter: r.message_counter,
                    messages: r.odid.to_vec(),
                })
            }));
        }
    }
    out.retain(|f| match f {
        Found::RemoteId(r) => xng_odid::parse_messages(&r.messages).is_ok(),
        Found::France(_, fields) => FrenchBeacon::decode(fields).is_some(),
        Found::Maker(..) => true,
    });
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The message pack of the reference decoder's sample capture.
    pub const PACK: &str = "f0190500004d464731413031323334353637383900000000000050f610005c527ebcba251ba88cb4b60000aa099808394100000a00300052656372656174696f6e616c00000000000000000000004004a485251b6edbb3b601003200000000150000000000000050004742522d4f502d31323341424344000000000000000000";
    pub const SENDER: [u8; 6] = [0x84, 0xcc, 0xa8, 0x60, 0x43, 0x24];

    pub fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn header(subtype: u8, addr1: [u8; 6], addr3: [u8; 6]) -> Vec<u8> {
        [&[subtype << 4, 0, 0, 0][..], &addr1, &SENDER, &addr3, &[0, 0]].concat()
    }

    pub fn beacon(counter: u8, messages: &[u8]) -> Vec<u8> {
        let mut f = header(8, [0xff; 6], SENDER);
        f.extend([0; 12]);
        f.extend([0, 3, b'R', b'I', b'D', 3, 1, 6]);
        f.extend([221, 5 + messages.len() as u8, 0xFA, 0x0B, 0xBC, 0x0D, counter]);
        f.extend(messages);
        f
    }

    pub fn nan(counter: u8, messages: &[u8]) -> Vec<u8> {
        let mut f = header(13, nan::NAN_NETWORK_ID, nan::RID_CLUSTER_ID);
        f.extend([4, 9, 0x50, 0x6F, 0x9A, 0x13]);
        let info = 1 + messages.len();
        f.push(nan::attr::SERVICE_DESCRIPTOR);
        f.extend((10 + info as u16).to_le_bytes());
        f.extend(nan::RID_SERVICE_ID);
        f.extend([1, 0, 0x10, info as u8, counter]);
        f.extend(messages);
        f
    }

    pub fn french_beacon(fields: &[u8]) -> Vec<u8> {
        let mut f = header(8, [0xff; 6], SENDER);
        f.extend([0; 12]);
        f.extend([221, 4 + fields.len() as u8, 0x6A, 0x5C, 0x35, 0x01]);
        f.extend(fields);
        f
    }

    /// A Parrot Mambo's access point.
    pub fn mambo() -> Vec<u8> {
        let mut f = header(8, [0xff; 6], SENDER);
        f.extend([0; 12]);
        f.extend([0, 12]);
        f.extend(b"Mambo_675393");
        f.extend([3, 1, 6]);
        f
    }

    /// Version, French ID, latitude 48.85837, longitude 2.29448, 100 m.
    pub fn french_fields() -> Vec<u8> {
        let mut f = vec![1, 1, 1, 2, 30];
        f.extend(b"ABC123000000000000000000000042");
        f.extend(unhex("0404004a8d5d050400038048"));
        f.extend([6, 2, 0, 100]);
        f
    }

    #[test]
    fn finds_the_french_beacon() {
        let fields = french_fields();
        assert_eq!(remote_id(&french_beacon(&fields)), [Found::France(SENDER, fields)]);
        assert!(remote_id(&french_beacon(&[1, 1, 1])).is_empty());
    }

    #[test]
    fn finds_drones_by_their_network_name() {
        assert_eq!(maker(&mambo()), Some(Found::Maker(SENDER, mambo())));
        // "RID" is nobody's; neither is a frame of another kind.
        assert_eq!(maker(&beacon(1, &[0; 25])), None);
        assert_eq!(maker(&nan(1, &[0; 25])), None);
        (0..mambo().len()).for_each(|n| drop(maker(&mambo()[..n])));
    }

    #[test]
    fn finds_beacon_and_nan_payloads() {
        let pack = unhex(PACK);
        for (mpdu, transport) in [(beacon(208, &pack), Transport::WifiBeacon), (nan(208, &pack), Transport::WifiNan)] {
            assert_eq!(remote_id(&mpdu), [Found::RemoteId(RemoteId { transport, sender: SENDER, counter: 208, messages: pack.clone() })]);
        }
    }

    #[test]
    fn ignores_other_traffic_and_undecodable_payloads() {
        assert!(remote_id(&[]).is_empty());
        assert!(remote_id(&beacon(1, &[0x72; 25])).is_empty());
        assert!(remote_id(&nan(1, &[0xF2, 24, 1, 0])).is_empty());
        // A data frame with the same bytes.
        let mut f = beacon(1, &unhex(PACK));
        f[0] = 0x08;
        assert!(remote_id(&f).is_empty());
        // Cut anywhere, a frame never panics.
        for f in [beacon(1, &unhex(PACK)), nan(1, &unhex(PACK))] {
            (0..f.len()).for_each(|n| drop(remote_id(&f[..n])));
        }
    }
}
