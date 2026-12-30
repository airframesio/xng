//! The serial protocol: one frame per line, as `xng extern --format mini`
//! reads it. Status goes out on lines that start with `#`.

use crate::RemoteId;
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
    /// Wi-Fi channel it was heard on.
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

/// A FANET packet from a LoRa radio.
pub struct FanetLine<'a> {
    pub rssi_dbm: i16,
    pub snr_db: f32,
    pub frequency_hz: u32,
    pub payload: &'a [u8],
}

impl fmt::Display for FanetLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fanet rssi={} snr={} freq={} {}", self.rssi_dbm, self.snr_db, self.frequency_hz, Hex(self.payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rid::tests::{beacon, nan, unhex, PACK};
    use crate::remote_id;

    /// xng's own test (`src/commands/extern_mini.rs`) reads this same file,
    /// so the two ends of the serial line cannot drift apart unnoticed.
    #[test]
    fn prints_what_xng_reads() {
        let rid = |mpdu: &[u8], rssi_dbm, channel| {
            RidLine { rid: &remote_id(mpdu)[0], rssi_dbm, channel }.to_string()
        };
        // A UAV near Innsbruck, 1500 m, 36 km/h.
        let fanet = unhex("4111ce03").into_iter().chain(unhex(FANET_TRACKING)).collect::<Vec<_>>();
        let got = [
            "# xng-mini test".to_string(),
            rid(&beacon(208, &unhex(PACK)), -71, 6),
            rid(&nan(209, &unhex(PACK)), -80, 149),
            FanetLine { rssi_dbm: -97, snr_db: 7.5, frequency_hz: 868_200_000, payload: &fanet }.to_string(),
        ]
        .join("\n");
        assert_eq!(got, include_str!("../../../testdata/lines.txt").trim_end());
    }

    const FANET_TRACKING: &str = "b43643781908dcf5480c40";
}
