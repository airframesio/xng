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
//! `meshtastic` and `meshcore` lines look like `fanet` ones. These hold, in turn,
//! a whole 802.11 beacon, advertising data, an AIS frame with its checksum, an
//! APRS packet as LoRa carries it, POCSAG batches without their sync codewords, and
//! what came behind an ATCS frame sync, a 1 being the higher tone:
//!
//! ```text
//! wifi_drone mac=aa:bb:cc:dd:ee:ff rssi=-60 freq=2437000000 80000000...
//! bt_adv mac=aa:bb:cc:dd:ee:ff addr=random adv=legacy rssi=-66 020106...
//! ais rssi=-97 freq=161975000 04577fe2...
//! aprs_lora rssi=-97 snr=3 freq=433775000 sf=12 bw=125000 3cff0144...
//! pocsag rssi=-97 freq=439987500 baud=1200 7a89c197...
//! atcs rssi=-97 freq=896887500 a3f0...
//! ```
//!
//! Lines starting with `#` are the board's status and are skipped, and so is
//! whatever the chip's boot loader prints before the firmware starts, and the
//! board's answers to commands, which start with `@`.

use super::extern_odid::{self, unhex};
use chrono::Utc;
use xng_mode_adsl::{demod::Phy, AdslFrame};
use xng_mode_ais::{channel_letter, frame::HdlcDeframer, modulate::hdlc_bits, nmea::SentenceBuilder};
use xng_mode_atcs::{radio, AtcsDecoded, IndicationTracker};
use xng_mode_bluetooth::{ble, ble_drone_sighting, ble_report_to_message};
use xng_mode_lora::{to_drone_message, to_message, RadioPacket, RadioPackets};
use xng_mode_rid_wifi::RidWifiDecoder;
use xng_types::{AppInfo, Message, MessageBody, Mode, Provenance, SignalQuality, StationIdentity};
use xng_wifi::WifiFrame;

/// One board's session; state never outlives it.
pub struct Input {
    odid: extern_odid::Input,
    lora: RadioPackets,
    wifi: RidWifiDecoder,
    nmea: SentenceBuilder,
    /// What ATCS signals and switches last reported.
    atcs: IndicationTracker,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            odid: Default::default(),
            lora: RadioPackets::new(&xng_mode_lora::config()),
            wifi: RidWifiDecoder::new(),
            nmea: SentenceBuilder::new(),
            atcs: IndicationTracker::default(),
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
    baud: u32,
    /// Bluetooth: a random address, not one the maker was given.
    random: bool,
    extended: bool,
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
                Some(("baud", v)) => w.baud = v.parse().ok()?,
                Some(("addr", v)) => w.random = v == "random",
                Some(("adv", v)) => w.extended = v == "extended",
                Some(_) => {}
                None => w.payload = unhex(tok)?,
            }
        }
        (!w.payload.is_empty()).then_some(w)
    }

    /// What the radio reports of a signal, which is less than xng measures.
    fn signal(&self) -> SignalQuality {
        SignalQuality { rssi_db: self.rssi, ..Default::default() }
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
            Some(("ais", rest)) => self.ais_line(rest, station).unwrap_or_default(),
            Some(("aprs_lora", rest)) => aprs_line(rest, station).into_iter().collect(),
            Some(("pocsag", rest)) => pocsag_line(rest, station).unwrap_or_default(),
            Some(("atcs", rest)) => self.atcs_line(rest, station).unwrap_or_default(),
            Some(("bt_adv", rest)) => bluetooth_line(rest, station).unwrap_or_default(),
            Some(("wifi_drone", rest)) => self.maker_line(rest, station).unwrap_or_default(),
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

    fn ais_line(&mut self, rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
        let w = Words::parse(rest)?;
        // Back to the bits on air, for the one place that takes frames apart.
        let mut deframer = HdlcDeframer::new();
        let frame = hdlc_bits(&w.payload).into_iter().find_map(|b| deframer.push_bit(b))?;
        let nmea = self.nmea.encode(&frame.message_bits, channel_letter(w.freq));
        let mut m = xng_mode_ais::to_message(&frame, nmea, w.freq, 0.0, source(station));
        m.signal = w.signal();
        Some(vec![m])
    }

    /// The first frame lost its sync to the radio; others may follow.
    fn atcs_line(&mut self, rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
        let w = Words::parse(rest)?;
        let sync = !radio::FRAME_SYNC << (64 - radio::FRAME_SYNC_BITS);
        let mut on_air = bits(&sync.to_be_bytes()[..5]);
        on_air.extend(bits(&w.payload));
        let mut decoder = radio::FrameDecoder::new();
        let mut out = Vec::new();
        for frame in on_air.into_iter().filter_map(|b| decoder.push(b)) {
            let d = AtcsDecoded::from_frame_tracked(frame, &mut self.atcs);
            if d.is_message() {
                let mut m = xng_mode_atcs::to_message(&d, w.freq, 0.0, source(station));
                m.signal = w.signal();
                out.push(m);
            }
        }
        Some(out)
    }

    fn maker_line(&mut self, rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
        let w = Words::parse(rest)?;
        let frame = WifiFrame {
            timestamp: Utc::now(),
            frequency_hz: Some(w.freq).filter(|f| *f > 0),
            channel: xng_wifi::channels::mhz_to_channel((w.freq / 1_000_000) as u32),
            rssi_dbm: w.rssi.map(|r| r as i8),
            noise_dbm: None,
            rate_kbps: None,
            fcs_ok: None,
            data: w.payload,
        };
        let mut out = self.wifi.handle_frame(&frame, None, &source(station));
        // As the other Remote ID lines.
        out.iter_mut().for_each(|m| m.mode = Mode::Extern);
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

/// The advertisement, and a sighting when its name is a drone's. The channel it
/// was heard on is not known.
fn bluetooth_line(rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
    let w = Words::parse(rest)?;
    let mac = w.mac?;
    let head = ble::build_adv_pdu(ble::PduType::AdvInd, w.random, &mac, &[]);
    let mut report = ble::AdvReport::from_pdu(&head, 37, ble::Phy::Le1M, true, w.rssi)?;
    // Without the header, which the board does not pass on.
    report.pdu = [&mac[..], &w.payload].concat();
    report.adv_data = w.payload.clone();
    let mut out = vec![ble_report_to_message(&report, 0, w.signal(), None, source(station))];
    out.extend(ble_drone_sighting(&report, 0, w.signal(), source(station)));
    for m in &mut out {
        match &mut m.body {
            MessageBody::Bluetooth { kind, details } => {
                *kind = if w.extended { "extended_advertisement" } else { "advertisement" }.into();
                forget_guesses(details);
            }
            MessageBody::Drone { details, .. } => forget_guesses(&mut details["link"]),
            _ => {}
        }
    }
    Some(out)
}

/// What only a receiver of the raw packet knows.
fn forget_guesses(details: &mut serde_json::Value) {
    if let Some(d) = details.as_object_mut() {
        for key in ["channel", "pdu_type", "phy", "ch_sel"] {
            d.remove(key);
        }
    }
}

/// LoRa APRS: three bytes and the packet as text, `CALL>DEST,PATH:info`. Some
/// trackers leave the three bytes out.
fn aprs_line(rest: &str, station: &StationIdentity) -> Option<Message> {
    let w = Words::parse(rest)?;
    let text = w.payload.strip_prefix(b"<\xFF\x01").unwrap_or(&w.payload);
    let colon = text.iter().position(|b| *b == b':')?;
    let (from, path) = std::str::from_utf8(&text[..colon]).ok()?.split_once('>')?;
    // A digipeater that passed it on has a star, which has no place here.
    let call = |s: &str| -> Option<(String, u8)> {
        let (name, ssid) = s.trim_end_matches('*').split_once('-').unwrap_or((s.trim_end_matches('*'), "0"));
        let fine = (1..=6).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric());
        fine.then_some((name.to_uppercase(), ssid.parse().ok().filter(|n| *n < 16)?))
    };
    let from = call(from)?;
    let path: Vec<_> = path.split(',').map(call).collect::<Option<_>>()?;
    let (to, via) = path.split_first()?;
    let via: Vec<_> = via.iter().map(|(c, n)| (c.as_str(), *n)).collect();
    let ax25 = xng_mode_aprs::ax25::build_ui_frame((&to.0, to.1), (&from.0, from.1), &via, &text[colon + 1..]);
    let mut m = xng_mode_aprs::to_message(&xng_mode_aprs::decode_frame(&ax25)?, w.freq, 0.0, source(station));
    m.signal = SignalQuality { snr_db: Some(w.snr), ..w.signal() };
    if let MessageBody::Aprs { details, .. } = &mut m.body {
        details["lora"] = serde_json::json!({ "sf": w.sf, "bw_khz": w.bw_hz / 1000.0 });
    }
    m.raw = Some(w.payload);
    Some(m)
}

fn pocsag_line(rest: &str, station: &StationIdentity) -> Option<Vec<Message>> {
    let w = Words::parse(rest)?;
    let sync = xng_mode_pocsag::bch::SYNC_CODEWORD.to_be_bytes();
    let on_air: Vec<u8> = w.payload.chunks(64).flat_map(|batch| [&sync, batch].concat()).collect();
    let frames = xng_mode_pocsag::decode_bits(&bits(&on_air), w.baud);
    let one = |f| {
        let mut m = xng_mode_pocsag::to_message(f, w.freq, 0.0, source(station));
        m.signal = w.signal();
        m
    };
    Some(frames.iter().map(one).collect())
}

/// The first bit of a byte is its highest.
fn bits(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1)).collect()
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
        // device's drone detection, Meshtastic, MeshCore, ADS-L, a Parrot's
        // network, two Bluetooth devices and the second as a drone, a ship, APRS, a
        // page, a code line indication.
        assert_eq!(msgs.len(), 18, "{msgs:#?}");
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
        let MessageBody::Drone { details, .. } = &msgs[10].body else { panic!() };
        assert_eq!((&details["model"], msgs[10].mode, msgs[10].frequency_hz), (&"Mambo".into(), Mode::Extern, 2_437_000_000));
        for (m, how) in msgs[11..13].iter().zip(["advertisement", "extended_advertisement"]) {
            let MessageBody::Bluetooth { kind, details } = &m.body else { panic!("{m:?}") };
            assert_eq!((m.mode, kind.as_str(), &details["address"]), (Mode::Ble, how, &"84:CC:A8:60:43:24".into()));
            assert_eq!((details.get("channel"), m.signal.rssi_db), (None, Some(-66.0)));
        }
        let MessageBody::Drone { details, .. } = &msgs[13].body else { panic!() };
        assert_eq!((&details["model"], details["link"].get("channel")), (&"Mambo".into(), None));
        let MessageBody::Ais { nmea, mmsi, details, .. } = &msgs[14].body else { panic!() };
        assert_eq!((mmsi, nmea.len(), &nmea[0][..14]), (&Some(366_999_712), 1, "!AIVDM,1,1,,A,"));
        assert!((details.as_ref().unwrap()["lat"].as_f64().unwrap() - 37.8021).abs() < 1e-3);
        let MessageBody::Aprs { kind, details } = &msgs[15].body else { panic!() };
        assert_eq!((kind.as_str(), &details["source"], &details["dest"]), ("position", &"DL1ABC-7".into(), &"APLT00".into()));
        assert!((details["lat"].as_f64().unwrap() - 48.875).abs() < 1e-3 && msgs[15].signal.snr_db == Some(3.0));
        let MessageBody::Pocsag { details, .. } = &msgs[16].body else { panic!() };
        assert_eq!((&details["capcode"], &details["baud"]), (&1_234_568.into(), &1200.into()));
        assert_eq!(details["text"], "Test page from xng-mini that is long enough to need two batches");
        let MessageBody::Atcs { kind, .. } = &msgs[17].body else { panic!() };
        assert_eq!((kind.as_str(), msgs[17].mode, msgs[17].decode.crc_ok), ("data", Mode::Atcs, true));
    }

    #[test]
    fn skips_status_and_boot_loader_lines() {
        let st = StationIdentity::new("T");
        let mut input = Input::default();
        for l in ["", "# xng-mini 0.1.0", "ESP-ROM:esp32s3-20210327", "I (24) boot: ESP-IDF v5.5 2nd stage bootloader", "fanet", "fanet rssi=-9 zz", "wifi_beacon", "@ 200 {}", "ads_l rssi=-9 00112233", "wifi_france 0101", "ais rssi=-9 0011", "aprs_lora 3cff01", "aprs_lora 413a3e42", "pocsag baud=1200 00", "pocsag 00", "atcs 00", "bt_adv 0201", "wifi_drone 80"] {
            assert!(input.parse_line(l, &st).is_empty(), "{l}");
        }
    }
}
