//! `xng extern --format mini`: the serial output of an xng-mini board
//! (`mini/` in this repository), one received frame per line.
//!
//! Remote ID lines are those of `--format odid` (see [`super::extern_odid`]).
//! A board with an SX1262 also sends FANET packets:
//!
//! ```text
//! wifi_beacon 208 mac=aa:bb:cc:dd:ee:ff rssi=-71 freq=2437000000 f019...
//! fanet rssi=-97 snr=7.5 freq=868200000 4111ce03...
//! ```
//!
//! Lines starting with `#` are the board's status and are skipped, and so is
//! whatever the chip's boot loader prints before the firmware starts.

use super::extern_odid::{self, unhex};
use xng_mode_lora::{fanet, to_drone_message, to_message, FanetPackets};
use xng_types::{AppInfo, Message, Provenance, StationIdentity};

/// One board's session; state never outlives it.
#[derive(Default)]
pub struct Input {
    odid: extern_odid::Input,
    fanet: FanetPackets,
}

impl Input {
    /// Parse one line. A FANET packet from a UAV gives two messages, as it
    /// does when xng receives it: the FANET one and the drone detection.
    pub fn parse_line(&mut self, line: &str, station: &StationIdentity) -> Vec<Message> {
        let line = line.trim();
        match line.split_once(char::is_whitespace) {
            Some(("fanet", rest)) => self.fanet_line(rest, station).unwrap_or_default(),
            // Named transports only: `--format odid` also takes lines without
            // one, and boot loader output must not be tried as a frame.
            Some(("wifi_beacon" | "wifi_nan" | "bt_legacy" | "bt_long_range", _)) => {
                self.odid.parse_line(line, station).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    fn fanet_line(&mut self, rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
        let (mut rssi, mut snr, mut freq, mut payload) = (None, 0.0, fanet::EU_FREQ_HZ, None);
        for tok in rest.split_whitespace() {
            match tok.split_once('=') {
                Some(("rssi", v)) => rssi = v.parse().ok(),
                Some(("snr", v)) => snr = v.parse().ok()?,
                Some(("freq", v)) => freq = v.parse().ok()?,
                Some(_) => {}
                None => payload = unhex(tok),
            }
        }
        let frame = self.fanet.decode(payload?, freq, snr)?;
        let source = Provenance { station: station.clone(), app: AppInfo::xng(), sdr: None, channel: None };
        let mut out = vec![to_message(&frame, freq as u64, 0.0, source.clone())];
        out.extend(to_drone_message(&frame, freq as u64, 0.0, source));
        for m in &mut out {
            m.signal.rssi_db = rssi;
            // The radio reports neither.
            m.signal.freq_skew_hz = None;
            m.decode.fec_corrected = None;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{MessageBody, Mode};

    /// What the firmware's own tests say it prints (`mini/crates/xng-mini-core`).
    const GOLDEN: &str = include_str!("../../mini/testdata/lines.txt");

    #[test]
    fn reads_every_line_the_firmware_prints() {
        let st = StationIdentity::new("T");
        let mut input = Input::default();
        let msgs: Vec<Message> = GOLDEN.lines().flat_map(|l| input.parse_line(l, &st)).collect();
        // Beacon, NAN, FANET and the FANET device's drone detection.
        assert_eq!(msgs.len(), 4, "{msgs:#?}");
        for (m, freq) in msgs.iter().zip([2_437_000_000u64, 5_745_000_000]) {
            assert_eq!((m.mode, m.frequency_hz), (Mode::Extern, freq));
            let MessageBody::Drone { protocol, details, .. } = &m.body else { panic!("{m:?}") };
            assert_eq!(protocol, "open_drone_id");
            assert_eq!(details["id"], "MFG1A0123456789");
            assert_eq!(details["sender"], "84:cc:a8:60:43:24");
        }
        assert_eq!(msgs[0].signal.rssi_db, Some(-71.0));
        let fanet = &msgs[2];
        assert_eq!((fanet.mode, fanet.frequency_hz), (Mode::Fanet, 868_200_000));
        assert_eq!((fanet.signal.rssi_db, fanet.signal.snr_db), (Some(-97.0), Some(7.5)));
        let MessageBody::Fanet { kind, details } = &fanet.body else { panic!() };
        assert_eq!((kind.as_str(), details["address"].as_str()), ("tracking", Some("1103CE")));
        assert_eq!(details["lora"]["snr_db"], 7.5);
        assert!(matches!(&msgs[3].body, MessageBody::Drone { protocol, .. } if protocol == "fanet"));
    }

    #[test]
    fn skips_status_and_boot_loader_lines() {
        let st = StationIdentity::new("T");
        let mut input = Input::default();
        for l in ["", "# xng-mini 0.1.0", "ESP-ROM:esp32s3-20210327", "I (24) boot: ESP-IDF v5.5 2nd stage bootloader", "fanet", "fanet rssi=-9 zz", "wifi_beacon"] {
            assert!(input.parse_line(l, &st).is_empty(), "{l}");
        }
    }
}
