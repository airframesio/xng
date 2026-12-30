//! `xng extern --format mini`: the serial output of an xng-mini board
//! (`mini/` in this repository), one received frame per line.
//!
//! Remote ID lines are those of `--format odid` (see [`super::extern_odid`]).
//! The French beacon and what an SX1262 receives have lines of their own:
//!
//! ```text
//! wifi_beacon 208 mac=aa:bb:cc:dd:ee:ff rssi=-71 freq=2437000000 f019...
//! wifi_france mac=aa:bb:cc:dd:ee:ff rssi=-70 freq=2437000000 0101...
//! fanet rssi=-97 snr=7.5 freq=868200000 sf=7 bw=250000 4111ce03...
//! ads_l rssi=-97 freq=868200000 0057ee00...
//! ```
//!
//! `meshtastic` and `meshcore` lines look like `fanet` ones.
//!
//! Lines starting with `#` are the board's status and are skipped, and so is
//! whatever the chip's boot loader prints before the firmware starts, and the
//! board's answers to commands, which start with `@`.

use super::extern_odid::{self, unhex};
use chrono::Utc;
use xng_mode_adsl::{demod::Phy, AdslFrame};
use xng_mode_lora::{to_drone_message, to_message, RadioPacket, RadioPackets};
use xng_mode_rid_wifi::RidWifiDecoder;
use xng_types::{AppInfo, Message, Mode, Provenance, StationIdentity};

/// One board's session; state never outlives it.
pub struct Input {
    odid: extern_odid::Input,
    lora: RadioPackets,
    wifi: RidWifiDecoder,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            odid: Default::default(),
            lora: RadioPackets::new(&xng_mode_lora::config()),
            wifi: RidWifiDecoder::new(),
        }
    }
}

/// The `key=value` words of a line and its payload.
#[derive(Default)]
struct Words {
    mac: Option<[u8; 6]>,
    rssi: Option<f32>,
    snr: f32,
    freq: u64,
    sf: u8,
    bw_hz: f64,
    payload: Vec<u8>,
}

impl Words {
    fn parse(rest: &str) -> Option<Self> {
        let mut w = Self::default();
        for tok in rest.split_whitespace() {
            match tok.split_once('=') {
                Some(("mac", v)) => w.mac = Some(unhex(v)?.try_into().ok()?),
                Some(("rssi", v)) => w.rssi = v.parse().ok(),
                Some(("snr", v)) => w.snr = v.parse().ok()?,
                Some(("freq", v)) => w.freq = v.parse().ok()?,
                Some(("sf", v)) => w.sf = v.parse().ok()?,
                Some(("bw", v)) => w.bw_hz = v.parse().ok()?,
                Some(_) => {}
                None => w.payload = unhex(tok)?,
            }
        }
        (!w.payload.is_empty()).then_some(w)
    }
}

impl Input {
    /// Parse one line. A FANET packet from a UAV gives two messages, as it
    /// does when xng receives it: the FANET one and the drone detection.
    pub fn parse_line(&mut self, line: &str, station: &StationIdentity) -> Vec<Message> {
        let line = line.trim();
        match line.split_once(char::is_whitespace) {
            Some(("fanet", rest)) => self.lora_line(Mode::Fanet, rest, station).unwrap_or_default(),
            Some(("meshtastic", rest)) => self.lora_line(Mode::Meshtastic, rest, station).unwrap_or_default(),
            Some(("meshcore", rest)) => self.lora_line(Mode::MeshCore, rest, station).unwrap_or_default(),
            Some(("ads_l", rest)) => ads_l_line(rest, station).unwrap_or_default(),
            Some(("wifi_france", rest)) => self.france_line(rest, station).into_iter().collect(),
            // Named transports only: `--format odid` also takes lines without
            // one, and boot loader output must not be tried as a frame.
            Some(("wifi_beacon" | "wifi_nan" | "bt_legacy" | "bt_long_range", _)) => {
                self.odid.parse_line(line, station).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    fn lora_line(&mut self, mode: Mode, rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
        let w = Words::parse(rest)?;
        let how = RadioPacket { mode, sf: w.sf, bw_hz: w.bw_hz, snr_db: w.snr };
        let frame = self.lora.decode(how, w.payload)?;
        let mut out = vec![to_message(&frame, w.freq, 0.0, source(station))];
        out.extend(to_drone_message(&frame, w.freq, 0.0, source(station)));
        for m in &mut out {
            m.signal.rssi_db = w.rssi;
            // The radio reports neither.
            m.signal.freq_skew_hz = None;
            m.decode.fec_corrected = None;
        }
        Some(out)
    }

    fn france_line(&mut self, rest: &str, station: &StationIdentity) -> Option<Message> {
        let w = Words::parse(rest)?;
        let mut m = self.wifi.french_fields(w.mac?, &w.payload, Utc::now(), w.freq, w.rssi, &source(station))?;
        // As the other Remote ID lines.
        m.mode = Mode::Extern;
        Some(m)
    }
}

fn ads_l_line(rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
    let w = Words::parse(rest)?;
    let frame = AdslFrame::from_radio(w.payload, Phy::MBand, w.rssi.unwrap_or_default()).ok()?;
    let mut out = xng_mode_adsl::to_messages(&frame, w.freq, source(station));
    for m in &mut out {
        m.signal.rssi_db = w.rssi;
        // The radio reports neither.
        (m.signal.snr_db, m.signal.freq_skew_hz) = (None, None);
    }
    Some(out)
}

fn source(station: &StationIdentity) -> Provenance {
    Provenance { station: station.clone(), app: AppInfo::xng(), sdr: None, channel: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::MessageBody;

    /// What the firmware's own tests say it prints (`mini/crates/xng-mini-core`).
    const GOLDEN: &str = include_str!("../../mini/testdata/lines.txt");

    #[test]
    fn reads_every_line_the_firmware_prints() {
        let st = StationIdentity::new("T");
        let mut input = Input::default();
        let msgs: Vec<Message> = GOLDEN.lines().flat_map(|l| input.parse_line(l, &st)).collect();
        // Beacon, NAN, French beacon, Bluetooth 4 and 5, FANET and the FANET
        // device's drone detection, Meshtastic, MeshCore, ADS-L.
        assert_eq!(msgs.len(), 10, "{msgs:#?}");
        for (m, freq) in msgs.iter().zip([2_437_000_000u64, 5_745_000_000]) {
            assert_eq!((m.mode, m.frequency_hz), (Mode::Extern, freq));
            let MessageBody::Drone { protocol, details, .. } = &m.body else { panic!("{m:?}") };
            assert_eq!(protocol, "open_drone_id");
            assert_eq!(details["id"], "MFG1A0123456789");
            assert_eq!(details["sender"], "84:cc:a8:60:43:24");
        }
        assert_eq!(msgs[0].signal.rssi_db, Some(-71.0));
        let MessageBody::Drone { protocol, details, .. } = &msgs[2].body else { panic!() };
        assert_eq!((protocol.as_str(), msgs[2].mode, msgs[2].signal.rssi_db), ("french_rid", Mode::Extern, Some(-70.0)));
        assert_eq!((&details["lat"], &details["lon"], &details["alt_msl_m"]), (&48.85853.into(), &2.29448.into(), &100.into()));
        for (m, transport) in msgs[3..5].iter().zip(["bt_legacy", "bt_long_range"]) {
            let MessageBody::Drone { details, .. } = &m.body else { panic!("{m:?}") };
            assert_eq!((&details["transport"], &details["id"]), (&transport.into(), &"MFG1A0123456789".into()));
        }
        let fanet = &msgs[5];
        assert_eq!((fanet.mode, fanet.frequency_hz), (Mode::Fanet, 868_200_000));
        assert_eq!((fanet.signal.rssi_db, fanet.signal.snr_db), (Some(-97.0), Some(7.5)));
        let MessageBody::Fanet { kind, details } = &fanet.body else { panic!() };
        assert_eq!((kind.as_str(), details["address"].as_str()), ("tracking", Some("1103CE")));
        assert_eq!(details["lora"]["snr_db"], 7.5);
        assert!(matches!(&msgs[6].body, MessageBody::Drone { protocol, .. } if protocol == "fanet"));
        let MessageBody::Meshtastic { details, .. } = &msgs[7].body else { panic!() };
        assert_eq!((&details["text"], &details["lora"]["sf"]), (&"Hello from xng".into(), &11.into()));
        let MessageBody::MeshCore { details, .. } = &msgs[8].body else { panic!() };
        assert_eq!((&details["text"], &details["lora"]["bw_khz"]), (&"hello public".into(), &62.5.into()));
        let MessageBody::AdsL { kind, details } = &msgs[9].body else { panic!() };
        assert_eq!((kind.as_str(), details["address"].as_str()), ("traffic", Some("3C5EE2")));
        assert_eq!((msgs[9].signal.rssi_db, msgs[9].signal.snr_db), (Some(-97.0), None));
    }

    #[test]
    fn skips_status_and_boot_loader_lines() {
        let st = StationIdentity::new("T");
        let mut input = Input::default();
        for l in ["", "# xng-mini 0.1.0", "ESP-ROM:esp32s3-20210327", "I (24) boot: ESP-IDF v5.5 2nd stage bootloader", "fanet", "fanet rssi=-9 zz", "wifi_beacon", "@ 200 {}", "ads_l rssi=-9 00112233", "wifi_france 0101"] {
            assert!(input.parse_line(l, &st).is_empty(), "{l}");
        }
    }
}
