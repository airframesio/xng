//! The serial protocol: one frame per line, as `xng extern --format mini`
//! reads it. Status goes out on lines that start with `#`.

use crate::{modes::Task, Advert, RemoteId};
use crate::modes::POCSAG;
use core::fmt;

/// Bytes as lower-case hex.
pub struct Hex<'a>(pub &'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// An address as `aa:bb:cc:dd:ee:ff`.
pub struct Mac(pub [u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

/// A Remote ID frame and how it was received.
pub struct RidLine<'a> {
    pub rid: &'a RemoteId,
    pub rssi_dbm: i32,
    /// Wi-Fi channel it was heard on; 0 for Bluetooth, whose controller does
    /// not say.
    pub channel: u8,
}

impl fmt::Display for RidLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = self.rid;
        write!(f, "{} {} mac={} rssi={}", r.transport.as_str(), r.counter, Mac(r.sender), self.rssi_dbm)?;
        if let Some(mhz) = xng_wifi::channels::channel_to_mhz(self.channel.into()) {
            write!(f, " freq={mhz}000000")?;
        }
        write!(f, " {}", Hex(&r.messages))
    }
}

/// The French national Remote ID beacon: the fields after its type byte.
pub struct FrenchLine<'a> {
    pub sender: [u8; 6],
    pub fields: &'a [u8],
    pub rssi_dbm: i32,
    pub channel: u8,
}

impl fmt::Display for FrenchLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wifi_france mac={} rssi={}", Mac(self.sender), self.rssi_dbm)?;
        if let Some(mhz) = xng_wifi::channels::channel_to_mhz(self.channel.into()) {
            write!(f, " freq={mhz}000000")?;
        }
        write!(f, " {}", Hex(self.fields))
    }
}

/// A beacon from an access point that looks like a drone.
pub struct MakerLine<'a> {
    pub sender: [u8; 6],
    pub frame: &'a [u8],
    pub rssi_dbm: i32,
    pub channel: u8,
}

impl fmt::Display for MakerLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wifi_drone mac={} rssi={}", Mac(self.sender), self.rssi_dbm)?;
        if let Some(mhz) = xng_wifi::channels::channel_to_mhz(self.channel.into()) {
            write!(f, " freq={mhz}000000")?;
        }
        write!(f, " {}", Hex(self.frame))
    }
}

/// A Bluetooth LE advertisement.
pub struct AdvertLine<'a>(pub &'a Advert);

impl fmt::Display for AdvertLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let a = self.0;
        let (address, kind) = (if a.random { "random" } else { "public" }, if a.legacy { "legacy" } else { "extended" });
        write!(f, "bt_adv mac={} addr={address} adv={kind} rssi={} {}", Mac(a.sender), a.rssi_dbm, Hex(&a.data))
    }
}

/// A packet from an SX1262.
pub struct LoraLine<'a> {
    pub task: Task,
    pub config: &'a xng_mini_sx1262::Config,
    pub rssi_dbm: i16,
    pub snr_db: Option<f32>,
    pub payload: &'a [u8],
}

impl fmt::Display for LoraLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} rssi={}", self.task.mode.line, self.rssi_dbm)?;
        if let Some(snr) = self.snr_db {
            write!(f, " snr={snr}")?;
        }
        write!(f, " freq={}", self.config.frequency_hz())?;
        if let xng_mini_sx1262::Config::Lora(c) = self.config {
            write!(f, " sf={} bw={}", c.spreading_factor, c.bandwidth.hz())?;
        }
        if let (POCSAG, xng_mini_sx1262::Config::Fsk(c)) = (self.task.mode.id, self.config) {
            write!(f, " baud={}", c.bit_rate)?;
        }
        write!(f, " {}", Hex(self.payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::tests::AIS;
    use crate::rid::tests::{beacon, mambo, french_beacon, french_fields, nan, unhex, PACK, SENDER};
    use crate::{maker, modes::mode, remote_id, Found};

    /// xng's own test (`src/commands/extern_mini.rs`) reads this same file,
    /// so the two ends of the serial line cannot drift apart unnoticed.
    #[test]
    fn prints_what_xng_reads() {
        let rid = |mpdu: &[u8], rssi_dbm, channel| {
            match remote_id(mpdu).first().or(maker(mpdu).as_ref()).unwrap() {
                Found::RemoteId(rid) => RidLine { rid, rssi_dbm, channel }.to_string(),
                Found::France(sender, fields) => FrenchLine { sender: *sender, fields, rssi_dbm, channel }.to_string(),
                Found::Maker(sender, frame) => MakerLine { sender: *sender, frame, rssi_dbm, channel }.to_string(),
            }
        };
        let bluetooth = |transport, messages: &[u8]| {
            let rid = RemoteId { transport, sender: SENDER, counter: 5, messages: messages.to_vec() };
            RidLine { rid: &rid, rssi_dbm: -66, channel: 0 }.to_string()
        };
        let lora = |id, snr_db, payload: &str| {
            let task = mode(id).unwrap().task();
            LoraLine { task, config: &task.config().unwrap(), rssi_dbm: -97, snr_db, payload: &unhex(payload) }.to_string()
        };
        let advert = |legacy, data: &str| {
            AdvertLine(&Advert { sender: SENDER, random: false, legacy, rssi_dbm: -66, data: unhex(data) }).to_string()
        };
        // A UAV near Innsbruck, 1500 m, 36 km/h.
        let fanet = ["4111ce03", FANET_TRACKING].concat();
        let got = [
            "# xng-mini test".to_string(),
            rid(&beacon(208, &unhex(PACK)), -71, 6),
            rid(&nan(209, &unhex(PACK)), -80, 149),
            rid(&french_beacon(&french_fields()), -70, 6),
            bluetooth(xng_odid::Transport::BtLegacy, &unhex(PACK)[3..28]),
            bluetooth(xng_odid::Transport::BtLongRange, &unhex(PACK)),
            lora("fanet", Some(7.5), &fanet),
            lora("meshtastic", Some(-3.25), MESHTASTIC),
            lora("meshcore", Some(4.0), MESHCORE),
            lora("ads-l", None, ADS_L),
            rid(&mambo(), -60, 6),
            advert(true, "02010611074b5341"),
            advert(false, "0201060d094d616d626f5f363735333933"),
            lora("ais", None, AIS),
            lora("aprs-lora", Some(3.0), APRS),
            lora("pocsag", None, POCSAG_BATCHES),
            lora("atcs", None, ATCS),
        ]
        .join("\n");
        assert_eq!(got, include_str!("../../../testdata/lines.txt").trim_end());
    }

    const FANET_TRACKING: &str = "b43643781908dcf5480c40";
    // From the encoders and test data of xng's own decoders.
    const MESHTASTIC: &str = "ffffffff044e00007856341263080004ead4556b4fb618ac0b10f0b9e7fb0bc90a39";
    const MESHCORE: &str = "1502a10711280fd93818bfdbe56a47e14dc42db6d1c8f9306825ff459e797b8bc78574e6fb759d";
    const APRS: &str = "3cff01444c314142432d373e41504c5430302c57494445312d312a3a21343835322e35304e2f30303232302e3230453e48656c6c6f";
    const POCSAG_BATCHES: &str = "4b5a3cc995a79814cb820967f0f9d0a2b04cd51fbfbb611d887bbff2e76adab3cb772a5fc11713a3f0cb835aa979c23c91bf6d20ef982e14a6efd8dcd7e62a4dc117f051e09dd02fba64c3a6917efeddec12396e865f1dd08ba7999ec00004dc7a89c1977a89c1977a89c1977a89c1977a89c1977a89c1977a89c1977a89c197";
    const ATCS: &str = "0a063602c67454c81e44987116b4368d21025557757598af14397c24420391219448c0558bb04380aeac4947c3e64c3b215569db69f2b537026a8d6c2e446d172829108b16430a61aec37ce0cbc09eb0519f08c2c152227c26c5a851c0d50000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    const ADS_L: &str = "0057ee0023d80667955b5b5247bef24941c8d56aaacd0d5f";
}
