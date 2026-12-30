//! The serial protocol: one frame per line, as `xng extern --format mini`
//! reads it. Status goes out on lines that start with `#`.

use crate::{modes::Mode, RemoteId};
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

/// A packet from an SX1262.
pub struct LoraLine<'a> {
    pub mode: &'a Mode,
    pub config: &'a xng_mini_sx1262::Config,
    pub rssi_dbm: i16,
    pub snr_db: Option<f32>,
    pub payload: &'a [u8],
}

impl fmt::Display for LoraLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} rssi={}", self.mode.line, self.rssi_dbm)?;
        if let Some(snr) = self.snr_db {
            write!(f, " snr={snr}")?;
        }
        write!(f, " freq={}", self.config.frequency_hz())?;
        if let xng_mini_sx1262::Config::Lora(c) = self.config {
            write!(f, " sf={} bw={}", c.spreading_factor, c.bandwidth.hz())?;
        }
        write!(f, " {}", Hex(self.payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rid::tests::{beacon, french_beacon, french_fields, nan, unhex, PACK, SENDER};
    use crate::{modes::mode, remote_id, Found};

    /// xng's own test (`src/commands/extern_mini.rs`) reads this same file,
    /// so the two ends of the serial line cannot drift apart unnoticed.
    #[test]
    fn prints_what_xng_reads() {
        let rid = |mpdu: &[u8], rssi_dbm, channel| {
            match &remote_id(mpdu)[0] {
                Found::RemoteId(rid) => RidLine { rid, rssi_dbm, channel }.to_string(),
                Found::France(sender, fields) => FrenchLine { sender: *sender, fields, rssi_dbm, channel }.to_string(),
            }
        };
        let bluetooth = |transport, messages: &[u8]| {
            let rid = RemoteId { transport, sender: SENDER, counter: 5, messages: messages.to_vec() };
            RidLine { rid: &rid, rssi_dbm: -66, channel: 0 }.to_string()
        };
        let lora = |id, snr_db, payload: &str| {
            let mode = mode(id).unwrap();
            LoraLine { mode, config: &mode.config(None).unwrap(), rssi_dbm: -97, snr_db, payload: &unhex(payload) }.to_string()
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
        ]
        .join("\n");
        assert_eq!(got, include_str!("../../../testdata/lines.txt").trim_end());
    }

    const FANET_TRACKING: &str = "b43643781908dcf5480c40";
    // From the encoders and test data of xng's own decoders.
    const MESHTASTIC: &str = "ffffffff044e00007856341263080004ead4556b4fb618ac0b10f0b9e7fb0bc90a39";
    const MESHCORE: &str = "1502a10711280fd93818bfdbe56a47e14dc42db6d1c8f9306825ff459e797b8bc78574e6fb759d";
    const ADS_L: &str = "0057ee0023d80667955b5b5247bef24941c8d56aaacd0d5f";
}
