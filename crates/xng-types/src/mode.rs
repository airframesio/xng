use serde::{Deserialize, Serialize};
use std::fmt;

/// Decode modes xng knows about. Wave-1 native cores cover everything except
/// Iridium (wave 2); `Extern` marks messages injected by second-class wrapped
/// external decoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Plain-old ACARS on VHF (AM/MSK 2400 bd).
    AcarsPoa,
    /// VDL Mode 2 (D8PSK 31.5 kbps, AVLC).
    Vdl2,
    /// HF Data Link (ARINC 635).
    Hfdl,
    /// Inmarsat Classic Aero, L-band (P/R/T channels).
    AeroL,
    /// Inmarsat Classic Aero, C-band feeder bursts.
    AeroC,
    /// Inmarsat STD-C / EGC (SafetyNET, FleetNET).
    StdC,
    /// Maritime AIS (GMSK 9600 bd, ITU-R M.1371).
    Ais,
    /// Mode S / ADS-B on 1090 MHz.
    Adsb,
    /// Iridium (wave 2).
    Iridium,
    /// UAT 978 MHz — ADS-B downlink + FIS-B uplink (DO-282B).
    Uat,
    /// COSPAS-SARSAT 406 MHz distress beacons (ELT/EPIRB/PLB, C/S T.001).
    Sarsat,
    /// Digital Selective Calling (GMDSS, ITU-R M.493).
    Dsc,
    /// NAVTEX maritime safety broadcasts (SITOR-B / CCIR 476).
    Navtex,
    /// Radiosondes (Vaisala RS41 GFSK telemetry).
    Sonde,
    /// ADS-L light/drone electronic conspicuity (EASA SRD860).
    AdsL,
    /// ATCS — Advanced Train Control System rail data radio (AAR Spec-200).
    Atcs,
    /// ITC — Interoperable Train Control, the 220 MHz rail PTC radio network.
    Itc,
    /// FT8 — amateur weak-signal digital mode, 15 s periods (8-GFSK, LDPC).
    Ft8,
    /// FT4 — the faster contest variant of FT8, 7.5 s periods (4-GFSK).
    Ft4,
    /// WSPR — Weak Signal Propagation Reporter beacons, two-minute periods.
    Wspr,
    /// APRS / AX.25 packet radio (AFSK1200 Bell 202, 144.39 MHz et al.).
    Aprs,
    /// POCSAG radio paging (2-FSK, CCIR 584 / ITU-R M.584).
    Pocsag,
    /// Rail end-of-train / head-of-train telemetry (Manchester FSK, AAR S-9152).
    Eot,
    /// FLEX / FLEX-NEXT radio paging (2/4-FSK, 1600/3200/6400 bps).
    Flex,
    /// VDES ASM — VHF Data Exchange System Application-Specific Messages
    /// (the AIS 27/28 → ASM1/2 channels; ITU-R M.2092).
    Vdes,
    /// Multi-band radio time signals (WWV/WWVH/CHU on HF; WWVB/DCF77/MSF/JJY
    /// on LF). The decodable HF stations carry CHU AFSK or WWV 100 Hz BCD.
    Time,
    /// Airband voice (AM/NFM) channels: squelch-gated audio plus
    /// transmission start/end events.
    Airband,
    /// Meshtastic LoRa mesh packets (sync word 0x2B).
    Meshtastic,
    /// MeshCore LoRa mesh packets (sync word 0x12).
    MeshCore,
    /// Bluetooth 5 extended advertising and LE Coded PHY ("long range"),
    /// including broadcast Remote ID over Bluetooth 5 (2.4 GHz).
    Ble5,
    /// FANET (Flying Ad-hoc Network): LoRa tracking, names, messages and
    /// weather from paragliders, UAVs and ground stations (sync word 0xF1).
    Fanet,
    /// DME / TACAN ground transponders (962–1213 MHz pulse pairs, receive
    /// only): pair rate, Morse ident, channel and VOR/ILS pairing.
    Dme,
    /// VOR navaid monitoring: carrier, ident and receiver-derived radial
    /// (108–117.95 MHz). Receive only, not for navigation.
    Vor,
    /// ILS localizer (108.10–111.95 MHz) and glideslope (328.6–335.4 MHz)
    /// monitoring: DDM, SDM, ident. Receive only, not for navigation.
    Ils,
    /// RF drone fingerprinting: make/model and link type of drones and
    /// their controllers from the signal alone (wideband, no payload read).
    DroneRf,
    /// DJI DroneID: the vendor identification broadcast of DJI drones
    /// (OcuSync OFDM bursts on 2.4 / 5.8 GHz; legacy Wi-Fi beacon element).
    DjiDroneid,
    /// Encrypted drone link detection: control and video links (DJI
    /// OcuSync, ExpressLRS, Crossfire, ...) found by their signal shape,
    /// timing and hopping, without decoding. Receive only.
    DroneLink,
    /// Drone Remote ID over Wi-Fi: ASTM F3411 / EN 4709-002 beacon and NAN
    /// frames and the French beacon format, from a Wi-Fi adapter, a pcap or
    /// SDR IQ (802.11b DSSS).
    RidWifi,
    /// Analog FPV video transmitter detection (wideband FM PAL/NTSC video
    /// on the 5.8 GHz and 1.2/1.3 GHz channel plans). Detection only: no
    /// picture.
    Fpv,
    /// Drone Remote ID over Bluetooth (ASTM F3411 / EN 4709-002 Open Drone
    /// ID in Bluetooth 4 legacy and Bluetooth 5 long range advertisements).
    RidBt,
    /// Bluetooth Low Energy advertising (LE 1M GFSK on 2402/2426/2480 MHz):
    /// device sightings with decoded advertising data.
    Ble,
    /// Bluetooth Classic (BR/EDR) baseband: piconet access codes (LAP),
    /// packet headers, UAP recovery and inquiry-response FHS packets.
    BtClassic,
    /// Analog video (PAL / NTSC composite on an FM or AM carrier, as sent
    /// by analog FPV drone video transmitters): lock, signal details and the
    /// live picture.
    AnalogVideo,
    /// Message injected via a wrapped external decoder.
    Extern,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::AcarsPoa => "acars",
            Mode::Vdl2 => "vdl2",
            Mode::Hfdl => "hfdl",
            Mode::AeroL => "aero-l",
            Mode::AeroC => "aero-c",
            Mode::StdC => "std-c",
            Mode::Ais => "ais",
            Mode::Adsb => "adsb",
            Mode::Iridium => "iridium",
            Mode::Uat => "uat",
            Mode::Sarsat => "sarsat",
            Mode::Dsc => "dsc",
            Mode::Navtex => "navtex",
            Mode::Sonde => "sonde",
            Mode::AdsL => "ads-l",
            Mode::Atcs => "atcs",
            Mode::Itc => "itc",
            Mode::Ft8 => "ft8",
            Mode::Ft4 => "ft4",
            Mode::Wspr => "wspr",
            Mode::Aprs => "aprs",
            Mode::Pocsag => "pocsag",
            Mode::Eot => "eot",
            Mode::Flex => "flex",
            Mode::Vdes => "vdes",
            Mode::Time => "time",
            Mode::Airband => "airband",
            Mode::Meshtastic => "meshtastic",
            Mode::MeshCore => "meshcore",
            Mode::Ble5 => "ble5",
            Mode::Fanet => "fanet",
            Mode::Dme => "dme",
            Mode::Vor => "vor",
            Mode::Ils => "ils",
            Mode::DroneRf => "drone-rf",
            Mode::DjiDroneid => "dji-droneid",
            Mode::DroneLink => "drone-link",
            Mode::RidWifi => "rid-wifi",
            Mode::Fpv => "fpv",
            Mode::RidBt => "rid-bt",
            Mode::Ble => "ble",
            Mode::BtClassic => "bt-classic",
            Mode::AnalogVideo => "analog-video",
            Mode::Extern => "extern",
        }
    }

    /// All modes with planned native cores, in wave order.
    pub fn native_modes() -> &'static [Mode] {
        &[
            Mode::AcarsPoa,
            Mode::Ais,
            Mode::Adsb,
            Mode::Vdl2,
            Mode::StdC,
            Mode::AeroL,
            Mode::AeroC,
            Mode::Hfdl,
            Mode::Iridium,
            Mode::Uat,
            Mode::Sarsat,
            Mode::Dsc,
            Mode::Navtex,
            Mode::Sonde,
            Mode::AdsL,
            Mode::Atcs,
            Mode::Itc,
            Mode::Ft8,
            Mode::Ft4,
            Mode::Wspr,
            Mode::Aprs,
            Mode::Pocsag,
            Mode::Eot,
            Mode::Flex,
            Mode::Vdes,
            Mode::Time,
            Mode::Airband,
            Mode::Meshtastic,
            Mode::MeshCore,
            Mode::Ble5,
            Mode::Fanet,
            Mode::Dme,
            Mode::Vor,
            Mode::Ils,
            Mode::DroneRf,
            Mode::DjiDroneid,
            Mode::DroneLink,
            Mode::RidWifi,
            Mode::Fpv,
            Mode::Ble,
            Mode::BtClassic,
            Mode::AnalogVideo,
        ]
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "acars" | "poa" | "acars-poa" => Ok(Mode::AcarsPoa),
            "vdl2" | "vdlm2" | "vdl-m2" => Ok(Mode::Vdl2),
            "hfdl" => Ok(Mode::Hfdl),
            "aero-l" | "aerol" | "aero" => Ok(Mode::AeroL),
            "aero-c" | "aeroc" => Ok(Mode::AeroC),
            "std-c" | "stdc" | "egc" => Ok(Mode::StdC),
            "ais" => Ok(Mode::Ais),
            "adsb" | "ads-b" | "1090" | "modes" => Ok(Mode::Adsb),
            "iridium" | "irdm" => Ok(Mode::Iridium),
            "uat" | "uat978" | "978" => Ok(Mode::Uat),
            "sarsat" | "cospas-sarsat" | "cospas" | "406" => Ok(Mode::Sarsat),
            "dsc" => Ok(Mode::Dsc),
            "navtex" => Ok(Mode::Navtex),
            "sonde" | "radiosonde" | "rs41" => Ok(Mode::Sonde),
            "ads-l" | "adsl" | "ads-k" => Ok(Mode::AdsL),
            "atcs" => Ok(Mode::Atcs),
            "itc" | "ptc" | "itcnet" | "i-etms" => Ok(Mode::Itc),
            "ft8" => Ok(Mode::Ft8),
            "ft4" => Ok(Mode::Ft4),
            "wspr" => Ok(Mode::Wspr),
            "aprs" | "ax25" | "ax.25" | "packet" => Ok(Mode::Aprs),
            "pocsag" | "pager" | "paging" => Ok(Mode::Pocsag),
            "eot" | "hot" | "eotd" | "dpu" => Ok(Mode::Eot),
            "flex" | "flex-next" | "flexnext" => Ok(Mode::Flex),
            "vdes" | "vdes-asm" | "asm" => Ok(Mode::Vdes),
            "time" | "timesignal" | "time-signal" | "wwv" | "chu" => Ok(Mode::Time),
            "airband" | "voice" | "atc" => Ok(Mode::Airband),
            "meshtastic" | "mesh" => Ok(Mode::Meshtastic),
            "meshcore" => Ok(Mode::MeshCore),
            "ble5" | "bt5" | "ble-lr" | "ble-coded" | "ble-ext" => Ok(Mode::Ble5),
            "fanet" | "fanet+" | "fanet-plus" => Ok(Mode::Fanet),
            "dme" | "tacan" => Ok(Mode::Dme),
            "vor" | "dvor" | "vor-dme" | "vortac" => Ok(Mode::Vor),
            "ils" | "localizer" | "loc" | "glideslope" | "glidepath" | "gs" => Ok(Mode::Ils),
            "drone-rf" | "dronerf" | "rf-fingerprint" | "drone-fingerprint" => Ok(Mode::DroneRf),
            "dji-droneid" | "dji_droneid" | "djidroneid" | "droneid" | "dji" => Ok(Mode::DjiDroneid),
            "drone-link" | "dronelink" | "drone-links" | "ocusync" | "elrs" => Ok(Mode::DroneLink),
            "rid-wifi" | "ridwifi" | "wifi-rid" | "remoteid-wifi" | "remote-id-wifi" => {
                Ok(Mode::RidWifi)
            }
            "fpv" | "fpv-detect" | "analog-fpv" | "vtx" => Ok(Mode::Fpv),
            "rid-bt" | "ridbt" | "rid-bluetooth" | "remoteid-bt" | "remote-id-bt" => Ok(Mode::RidBt),
            "ble" | "btle" | "bluetooth-le" | "bluetooth-low-energy" => Ok(Mode::Ble),
            "bt-classic" | "btclassic" | "bluetooth" | "bluetooth-classic" | "bredr" | "br-edr" => {
                Ok(Mode::BtClassic)
            }
            "analog-video" | "analogvideo" | "atv" | "video" | "fpv-video" => Ok(Mode::AnalogVideo),
            other => Err(format!("unknown mode: {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_str() {
        for mode in Mode::native_modes() {
            if *mode == Mode::Extern {
                continue;
            }
            let parsed: Mode = mode.as_str().parse().unwrap();
            assert_eq!(parsed, *mode);
        }
    }

    #[test]
    fn rid_bt_names() {
        assert_eq!("rid-bt".parse::<Mode>(), Ok(Mode::RidBt));
        assert_eq!("RID-Bluetooth".parse::<Mode>(), Ok(Mode::RidBt));
        assert_eq!(Mode::RidBt.as_str(), "rid-bt");
        assert_eq!(serde_json::to_string(&Mode::RidBt).unwrap(), "\"rid_bt\"");
    }

    #[test]
    fn serde_snake_case() {
        assert_eq!(serde_json::to_string(&Mode::AcarsPoa).unwrap(), "\"acars_poa\"");
    }
}
