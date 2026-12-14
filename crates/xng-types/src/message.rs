use crate::{Mode, Provenance};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// RF signal measurements taken at decode time. All fields optional — not
/// every demodulator can estimate every quantity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SignalQuality {
    /// Received signal strength, dBFS (or dBm where calibrated).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi_db: Option<f32>,
    /// Estimated signal-to-noise ratio, dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr_db: Option<f32>,
    /// Noise floor estimate, dBFS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_db: Option<f32>,
    /// Carrier frequency offset from channel center, Hz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freq_skew_hz: Option<f32>,
    /// Receive time as a monotonic 12 MHz sample-clock tick (the dump1090 /
    /// Beast MLAT counter convention), derived from the frame's absolute
    /// sample offset rather than the wall clock — so the Beast feed is
    /// monotonic and consistent-rate (MLAT-client-acceptable). Mode S only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rx_ticks_12mhz: Option<u64>,
}

/// Decode/FEC quality for a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodeQuality {
    /// Whether the final integrity check (CRC/FCS/parity) passed.
    pub crc_ok: bool,
    /// Bits corrected by FEC (Viterbi/RS/etc.), where known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fec_corrected: Option<u32>,
    /// Residual uncorrected errors, where known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<u32>,
}

/// The ACARS application-layer fields common to POA, VDL2 (AOA), HFDL
/// (HFNPDU), Aero and Iridium carriage. ARINC 618 naming.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AcarsCore {
    /// ACARS mode character (e.g. '2').
    pub mode: char,
    /// Aircraft registration ("tail"), dot-padded form stripped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// Message label, e.g. `H1`, `Q0`, `_d`.
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sublabel: Option<String>,
    /// Multi-function identifier (follows the sublabel on H1 messages).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mfi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<char>,
    /// Technical ack character; `None` = NAK ('!').
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack: Option<char>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg_num: Option<String>,
    /// Message text payload (may be empty).
    pub text: String,
    /// True when more blocks follow (ETB rather than ETX).
    pub more_to_come: bool,
    /// True when `text` was reassembled from multiple blocks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reassembled: bool,
    /// Reassembly status as named by acarsdec/libacars (`complete`,
    /// `in progress`, `skipped`, `duplicate`, `out of sequence`); `None`
    /// when the message never passed through the reassembler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assstat: Option<String>,
    /// Decoded application layer (ADS-C, CPDLC envelope, media advisory,
    /// ...), as produced by xng-acars.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<serde_json::Value>,
    /// Transient carrier link wrapper that a native Airframes feed format
    /// needs but the public model doesn't carry: the VDL2 AVLC addresses and
    /// control field (`{src,dst,control}`, for dumpvdl2 `decoded:json`), the
    /// HFDL MPDU/LPDU addressing (`{who,bps}`, for dumphfdl `decoded:json`),
    /// the Aero AES/GES ids and channel (`{aes_id,ges_id,qno,refno,bit_rate,channel}`, for JAERO JDUMP) and
    /// the Iridium SBD header (for iridium-toolkit JSON). `#[serde(skip)]`
    /// keeps it out of every serialized output (JSONL, MQTT, asf-2.0); it
    /// rides in-memory only, from each mode's `to_message` to the
    /// `outputs::*_json` feed serializers. Not part of the message contract.
    #[serde(skip)]
    pub link: Option<serde_json::Value>,
}

/// Typed per-mode message bodies. Deliberately minimal for M0; each mode core
/// extends this as it lands. The raw payload always travels alongside in
/// [`Message::raw`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageBody {
    /// An ACARS message (any carrier: POA, AOA, HFDL, Aero, Iridium).
    Acars(AcarsCore),
    /// AIS: NMEA AIVDM sentences plus decoded essentials (extended later).
    Ais {
        nmea: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_type: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mmsi: Option<u32>,
        /// Decoded fields (position, kinematics, static/voyage data).
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },
    /// Mode S / ADS-B frame summary (positions/BDS depth land later).
    ModeS {
        df: u8,
        icao: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        callsign: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        altitude_ft: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        squawk: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        lat: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        lon: Option<f64>,
        /// Knots; see `speed_type` ("GS" ground / "AS" airspeed).
        #[serde(skip_serializing_if = "Option::is_none")]
        speed_kt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        speed_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        track_deg: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        vertical_rate_fpm: Option<i32>,
        /// Comm-B register content (BDS-inferred from DF20/21).
        #[serde(skip_serializing_if = "Option::is_none")]
        comm_b: Option<serde_json::Value>,
        /// ADS-B operational status (TC31: version/NACp/SIL/NIC-supp/GVA) or
        /// aircraft/emergency status (TC28).
        #[serde(skip_serializing_if = "Option::is_none")]
        adsb_status: Option<serde_json::Value>,
    },
    /// Iridium frame (ring alert, broadcast, ...).
    Iridium {
        kind: String,
        details: serde_json::Value,
    },
    /// VDL2 non-ACARS frame: AVLC link events (acks, XID handoffs) and
    /// ATN traffic, with addresses and decoded parameters.
    Vdl2 {
        kind: String,
        details: serde_json::Value,
    },
    /// HFDL non-ACARS event (squitter, logon, performance data, ...).
    Hfdl {
        kind: String,
        details: serde_json::Value,
    },
    /// Inmarsat STD-C / EGC packet (SafetyNET, FleetNET, system).
    StdC {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        details: serde_json::Value,
    },
    /// A frame decoded at link layer but with no (or not-yet-implemented)
    /// application-layer interpretation.
    /// Inmarsat Aero non-ACARS structures (C-channel assignments, ...).
    Aero {
        kind: String,
        details: serde_json::Value,
    },
    /// UAT 978 MHz frame — `kind` = "adsb" (downlink state vector) or
    /// "fisb" (uplink weather product); `details` carries the decoded fields.
    Uat {
        kind: String,
        details: serde_json::Value,
    },
    /// COSPAS-SARSAT 406 MHz distress beacon (ELT/EPIRB/PLB); `kind` = beacon
    /// protocol class, `details` = decoded beacon fields (ID, position, …).
    Sarsat {
        kind: String,
        details: serde_json::Value,
    },
    /// Digital Selective Calling message; `kind` = call format
    /// (distress/all-ships/individual/area), `details` = decoded fields.
    Dsc {
        kind: String,
        details: serde_json::Value,
    },
    /// NAVTEX message; `kind` = B2 subject indicator, `details` = station /
    /// serial / text.
    Navtex {
        kind: String,
        details: serde_json::Value,
    },
    /// Radiosonde telemetry frame (RS41); `kind` = sonde type, `details` =
    /// status / PTU / GPS fields.
    Sonde {
        kind: String,
        details: serde_json::Value,
    },
    /// ADS-L electronic-conspicuity frame; `kind` = message type, `details` =
    /// iConspicuity fields (position, track, …).
    AdsL {
        kind: String,
        details: serde_json::Value,
    },
    /// ATCS rail data-radio packet; `kind` = Spec-200 packet type, `details` =
    /// address/header fields.
    Atcs {
        kind: String,
        details: serde_json::Value,
    },
    /// ITC 220 MHz rail PTC link packet; `kind` = beacon / time / control /
    /// wayside / unicast / ..., `details` = decoded fields.
    Itc {
        kind: String,
        details: serde_json::Value,
    },
    /// FT8 or FT4 amateur weak-signal message (the mode says which); `kind` =
    /// cq / standard / free text / telemetry / ..., `details` = text,
    /// callsigns, locator, report, SNR, time and frequency offsets.
    Ft8 {
        kind: String,
        details: serde_json::Value,
    },
    /// WSPR beacon spot; `kind` = type1 / type2 / type3, `details` = callsign,
    /// locator, power, SNR, drift, time and frequency offsets.
    Wspr {
        kind: String,
        details: serde_json::Value,
    },
    /// APRS / AX.25 packet; `kind` = packet/data type (position/weather/message/
    /// status/telemetry/…), `details` = decoded AX.25 addresses + APRS fields.
    Aprs {
        kind: String,
        details: serde_json::Value,
    },
    /// POCSAG pager message; `kind` = message class (numeric/alpha/tone),
    /// `details` = capcode/function/address + decoded text.
    Pocsag {
        kind: String,
        details: serde_json::Value,
    },
    /// Rail EOT/HOT telemetry packet; `kind` = unit (eot/hot), `details` =
    /// unit address + brake-pipe pressure / motion / marker-light fields.
    Eot {
        kind: String,
        details: serde_json::Value,
    },
    /// FLEX pager message; `kind` = message class (alpha/numeric/tone),
    /// `details` = capcode/frame/cycle + decoded text.
    Flex {
        kind: String,
        details: serde_json::Value,
    },
    /// VDES Application-Specific Message; `kind` = ASM type, `details` =
    /// source MMSI + DAC/FID + decoded ASM payload fields.
    Vdes {
        kind: String,
        details: serde_json::Value,
    },
    /// Radio time signal (WWV/WWVH/CHU on HF; LF stations catalogued).
    /// `station` = call sign; `details` = decoded UTC (ISO-8601) + fields
    /// (year/doy/h/m/s), DUT1, flags, and sync confidence.
    Time {
        station: String,
        details: serde_json::Value,
    },
    /// Airband voice transmission event. `kind` = `tx_start` / `tx_end`;
    /// `details` = label, modulation, start/end, duration, levels, recording
    /// path and the mapped ATC frequency key (see `xng_mode_airband`).
    Airband {
        kind: String,
        details: serde_json::Value,
    },
    /// Meshtastic packet; `kind` = text/position/nodeinfo/telemetry/...
    /// (or `encrypted`), `details` = header, decrypted app fields and the
    /// LoRa link (`lora`: SF, BW, SNR).
    Meshtastic {
        kind: String,
        details: serde_json::Value,
    },
    /// MeshCore packet; `kind` = advert/channel_text/txt_msg/ack/trace/...,
    /// `details` = route, path and decoded payload fields.
    MeshCore {
        kind: String,
        details: serde_json::Value,
    },
    /// FANET frame; `kind` = tracking/ground_tracking/name/message/service/
    /// landmarks/thermal/hw_info/remote_config/ack, `details` = address,
    /// manufacturer and the decoded fields (position, altitude, aircraft
    /// type, weather ...) plus the LoRa link (`lora`).
    Fanet {
        kind: String,
        details: serde_json::Value,
    },
    /// DME ground transponder report; `kind` = `ident` / `status`,
    /// `details` = channel, pairing, pair rates and the decoded ident (see
    /// `xng_mode_dme`).
    Dme {
        kind: String,
        details: serde_json::Value,
    },
    /// Navaid observation (VOR, ILS localizer or glideslope) for one
    /// reporting interval. `kind` = `vor` / `localizer` / `glideslope`,
    /// `ident` = the voted Morse ident, `details` = status, levels, C/N0 and
    /// the radial or DDM/SDM measurements (see `xng_mode_navaid`).
    Navaid {
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        ident: Option<String>,
        details: serde_json::Value,
    },
    /// Drone / UAS detection from any source: broadcast Remote ID (Open Drone
    /// ID over Bluetooth or Wi-Fi), vendor telemetry, mesh position reports,
    /// or a position-less RF detection (video downlink, control link,
    /// fingerprint). `protocol` names what was heard (`open_drone_id`, ...),
    /// `kind` the message or event type, and `details` follows the common
    /// drone schema in [`crate::drone`]: `details.id` is the track key and
    /// the optional common keys (`lat`, `lon`, `alt_geo_m`, ...) are what the
    /// outputs and the dashboard read; anything else is protocol-specific.
    Drone {
        protocol: String,
        kind: String,
        details: serde_json::Value,
    },
    /// Bluetooth sighting. For BLE, `kind` = advertising PDU type (`adv_ind`,
    /// `scan_rsp`, …) and `details` = address, address type and the decoded
    /// advertising data. For Classic, `kind` = `inquiry` / `piconet` / `fhs`
    /// and `details` = LAP, recovered UAP and packet-header fields (see
    /// `xng_mode_bluetooth`).
    Bluetooth {
        kind: String,
        details: serde_json::Value,
    },
    Undecoded,
}

/// The normalized message: what every decode core emits onto the bus and
/// every output consumes. In-process form of the future asf-2.0 envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    /// Decode mode that produced this message.
    pub mode: Mode,
    /// Reception timestamp (UTC). Nanosecond precision where the source
    /// provides it.
    pub timestamp: DateTime<Utc>,
    /// RF carrier frequency in Hz (u64 — no MHz floats on the wire).
    pub frequency_hz: u64,
    #[serde(default)]
    pub signal: SignalQuality,
    #[serde(default)]
    pub decode: DecodeQuality,
    pub body: MessageBody,
    /// Raw frame payload (link-layer), preserved for re-decoding.
    #[serde(skip_serializing_if = "Option::is_none", with = "hex_bytes", default)]
    pub raw: Option<Vec<u8>>,
    pub source: Provenance,
}

/// Serialize raw bytes as lowercase hex for JSON friendliness.
mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(bytes) => {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                s.serialize_some(&hex)
            }
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let hex: Option<String> = Option::deserialize(d)?;
        match hex {
            None => Ok(None),
            Some(h) => {
                if h.len() % 2 != 0 {
                    return Err(serde::de::Error::custom("odd-length hex string"));
                }
                (0..h.len())
                    .step_by(2)
                    .map(|i| {
                        u8::from_str_radix(&h[i..i + 2], 16).map_err(serde::de::Error::custom)
                    })
                    .collect::<Result<Vec<u8>, _>>()
                    .map(Some)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppInfo, StationIdentity};

    fn sample() -> Message {
        Message {
            mode: Mode::AcarsPoa,
            timestamp: Utc::now(),
            frequency_hz: 131_550_000,
            signal: SignalQuality { rssi_db: Some(-21.5), snr_db: Some(12.0), ..Default::default() },
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Acars(AcarsCore {
                mode: '2',
                tail: Some("N123AB".into()),
                label: "Q0".into(),
                text: String::new(),
                ..Default::default()
            }),
            raw: Some(vec![0x2b, 0x2a, 0x16]),
            source: Provenance {
                station: StationIdentity::new("XX-TEST-ACARS"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn json_roundtrip() {
        let msg = sample();
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"2b2a16\""), "raw should be hex: {json}");
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back.frequency_hz, msg.frequency_hz);
        assert_eq!(back.raw, msg.raw);
    }
}
