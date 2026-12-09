//! RS41 XDATA: data from auxiliary instruments daisy-chained to the
//! sonde's serial port (ozone sondes, frost point hygrometers, backscatter
//! and particle sensors), carried in the extended frame's 0x7E block.
//!
//! The block body is one byte (not used here) followed by ASCII: two hex
//! digits of instrument type, two hex digits of position in the chain,
//! then the instrument's own fields. Every packet is passed on with its
//! type, chain position and raw text. Decoded as well:
//! - OIF411 (0x05) measurement packets (pump temperature, cell current,
//!   battery, pump current, external voltage) and its ID packets (serial,
//!   diagnostics word, software version, marked by a trailing `I`), from the
//!   Vaisala ozone sounding guide's field layout as also read by sondedump
//!   (MIT);
//! - V7 ECC ozone interface (0x01: cell current in nA, pump temperature in
//!   0.01 C, pump current mA, battery 0.1 V), from the public iMet radiosonde
//!   protocol notes (NOAA GML); iMet-4 sondes send the same fields in binary
//!   ([`ecc_from_bytes`]);
//! - CFH frost point hygrometer (0x08): its four raw fields (mirror
//!   temperature, optics voltage, optics temperature, battery) as numbers;
//!   their scaling is not public.
//!
//! Other instruments are identified by name only.

use serde::{Deserialize, Serialize};

/// Default ozone pump flow time, seconds per 100 ml, used for the ozone
/// partial pressure estimate when the pre-flight value is unknown.
pub const DEFAULT_OZONE_FLOW_S_PER_100ML: f64 = 28.5;

/// One instrument packet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XdataPacket {
    /// Instrument type code.
    pub instrument_id: u8,
    /// Instrument name, when the type is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<String>,
    /// Position in the daisy chain.
    pub chain: u8,
    /// The instrument's fields as sent (ASCII).
    pub raw: String,
    /// Decoded ozone measurement (OIF411, ECC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ozone: Option<Ozone>,
    /// OIF411 identification packet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oif411_id: Option<Oif411Id>,
    /// CFH raw fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfh: Option<CfhRaw>,
}

/// OIF411 identification packet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Oif411Id {
    pub serial: String,
    /// Diagnostics bits (0x0004 pump below -5 C, 0x0400 no pump battery).
    pub diagnostics: u16,
    pub software_version: f64,
}

/// CFH frost point hygrometer fields, unscaled.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CfhRaw {
    pub mirror_temp: u32,
    pub optics_voltage: u32,
    pub optics_temp: u32,
    pub battery: u32,
}

/// OIF411 ozone measurement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ozone {
    /// Pump temperature, degrees C.
    pub pump_temp_c: f64,
    /// Ozone cell current, microamperes.
    pub cell_current_ua: f64,
    /// Ozone sonde battery, volts.
    pub battery_v: f64,
    /// Pump motor current, mA.
    pub pump_current_ma: f64,
    /// External voltage, volts (OIF411 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext_voltage_v: Option<f64>,
    /// Ozone partial pressure estimate, mPa, assuming the default pump
    /// flow time and no background current correction.
    pub partial_pressure_mpa: f64,
    /// Ozone mixing ratio estimate, ppbv, when the air pressure is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixing_ratio_ppbv: Option<f64>,
}

/// Instrument names by type code.
pub fn instrument_name(id: u8) -> Option<&'static str> {
    Some(match id {
        0x01 => "ECC",
        0x05 => "OIF411",
        0x08 => "CFH",
        0x10 => "FPH",
        0x19 => "COBALD",
        0x28 => "SLW",
        0x38 | 0x45 => "POPS",
        0x39 => "OPC",
        0x3C => "PCFH",
        0x3D => "FLASH-B",
        0x3E => "TRAPS",
        0x3F => "SKYDEW",
        0x41 => "CICANUM",
        _ => return None,
    })
}

fn hex(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// Ozone partial pressure, mPa, from cell current (uA), pump temperature
/// (K) and pump flow time (s per 100 ml).
pub fn ozone_partial_pressure_mpa(current_ua: f64, pump_temp_k: f64, flow_s_per_100ml: f64) -> f64 {
    4.307e-3 * current_ua * pump_temp_k * flow_s_per_100ml
}

/// Ozone volume mixing ratio, ppbv.
pub fn ozone_mixing_ratio_ppbv(partial_pressure_mpa: f64, pressure_hpa: f64) -> Option<f64> {
    (pressure_hpa > 0.0).then(|| partial_pressure_mpa * 1e4 / pressure_hpa)
}

fn parse_oif411(fields: &str) -> Option<Ozone> {
    let f = fields.get(..16)?;
    let t = hex(&f[0..4])?;
    let pump_temp_c = if t & 0x8000 != 0 { -1.0 } else { 1.0 } * (t & 0x7FFF) as f64 * 0.01;
    let cell_current_ua = hex(&f[4..9])? as f64 * 1e-5;
    let battery_v = hex(&f[9..11])? as f64 / 10.0;
    let pump_current_ma = hex(&f[11..14])? as f64;
    let ext_voltage_v = hex(&f[14..16])? as f64 / 10.0;
    Some(Ozone {
        pump_temp_c,
        cell_current_ua,
        battery_v,
        pump_current_ma,
        ext_voltage_v: Some(ext_voltage_v),
        partial_pressure_mpa: ozone_partial_pressure_mpa(
            cell_current_ua,
            pump_temp_c + 273.15,
            DEFAULT_OZONE_FLOW_S_PER_100ML,
        ),
        mixing_ratio_ppbv: None,
    })
}

fn ozone(cell_current_ua: f64, pump_temp_c: f64, battery_v: f64, pump_current_ma: f64) -> Ozone {
    Ozone {
        pump_temp_c,
        cell_current_ua,
        battery_v,
        pump_current_ma,
        ext_voltage_v: None,
        partial_pressure_mpa: ozone_partial_pressure_mpa(
            cell_current_ua,
            pump_temp_c + 273.15,
            DEFAULT_OZONE_FLOW_S_PER_100ML,
        ),
        mixing_ratio_ppbv: None,
    }
}

/// V7 ECC fields: cell current (nA), pump temperature (0.01 C, signed),
/// pump current (mA), battery (0.1 V).
pub fn ecc_from_bytes(b: &[u8]) -> Option<Ozone> {
    let b = b.get(..6)?;
    let current = u16::from_be_bytes([b[0], b[1]]) as f64 / 1000.0;
    let temp = i16::from_be_bytes([b[2], b[3]]) as f64 / 100.0;
    Some(ozone(current, temp, b[5] as f64 / 10.0, b[4] as f64))
}

fn parse_ecc(fields: &str) -> Option<Ozone> {
    let f = fields.get(..12).filter(|f| f.is_ascii())?;
    let mut b = [0u8; 6];
    for (i, x) in b.iter_mut().enumerate() {
        *x = hex(&f[2 * i..2 * i + 2])? as u8;
    }
    ecc_from_bytes(&b)
}

fn parse_oif411_id(fields: &str) -> Option<Oif411Id> {
    if fields.as_bytes().get(16) != Some(&b'I') {
        return None;
    }
    Some(Oif411Id {
        serial: fields.get(0..8)?.trim().to_string(),
        diagnostics: hex(fields.get(8..12)?)? as u16,
        software_version: hex(fields.get(12..16)?)? as f64 / 100.0,
    })
}

fn parse_cfh(fields: &str) -> Option<CfhRaw> {
    Some(CfhRaw {
        mirror_temp: hex(fields.get(0..6)?)?,
        optics_voltage: hex(fields.get(6..12)?)?,
        optics_temp: hex(fields.get(12..16)?)?,
        battery: hex(fields.get(16..20)?)?,
    })
}

/// Parse one XDATA block body (after `ID | LEN`, before the CRC).
pub fn parse_block(body: &[u8]) -> Option<XdataPacket> {
    let text: String = body
        .get(1..)?
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let instrument_id = hex(text.get(0..2)?)? as u8;
    let chain = hex(text.get(2..4)?)? as u8;
    let fields = text.get(4..).unwrap_or("").trim_end().to_string();
    let name = instrument_name(instrument_id);
    let oif411_id = (instrument_id == 0x05)
        .then(|| parse_oif411_id(&fields))
        .flatten();
    let ozone = match instrument_id {
        0x05 if oif411_id.is_none() => parse_oif411(&fields),
        0x01 => parse_ecc(&fields),
        _ => None,
    };
    let cfh = (instrument_id == 0x08)
        .then(|| parse_cfh(&fields))
        .flatten();
    Some(XdataPacket {
        instrument_id,
        instrument: name.map(str::to_string),
        chain,
        raw: fields,
        ozone,
        oif411_id,
        cfh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oif411_measurement() {
        // Pump 25.60 C, 2.5 uA, 14.0 V, 100 mA, 14.4 V.
        let body = b"\x0005010A003D0908C06490";
        let p = parse_block(body).unwrap();
        assert_eq!(p.instrument_id, 5);
        assert_eq!(p.chain, 1);
        assert_eq!(p.instrument.as_deref(), Some("OIF411"));
        let o = p.ozone.unwrap();
        assert!((o.pump_temp_c - 25.6).abs() < 1e-9);
        assert!((o.cell_current_ua - 2.50000).abs() < 1e-9);
        assert!((o.battery_v - 14.0).abs() < 1e-9);
        assert!((o.pump_current_ma - 100.0).abs() < 1e-9);
        assert!((o.ext_voltage_v.unwrap() - 14.4).abs() < 1e-9);
        // 4.307e-3 * 2.5 * 298.75 * 28.5 = 91.68 mPa
        assert!((o.partial_pressure_mpa - 91.68).abs() < 0.01);
    }

    #[test]
    fn oif411_id_packet_is_not_a_measurement() {
        let p = parse_block(b"\x000501R2023485000000C8I").unwrap();
        assert!(p.ozone.is_none());
        let id = p.oif411_id.unwrap();
        assert_eq!(id.serial, "R2023485");
        assert_eq!(id.diagnostics, 0);
        assert!((id.software_version - 2.0).abs() < 1e-9);
    }

    #[test]
    fn ecc_v7() {
        // 2.500 uA, -1.50 C, 90 mA, 14.2 V.
        let p = parse_block(b"\x00010109C4FF6A5A8E").unwrap();
        assert_eq!(p.instrument.as_deref(), Some("ECC"));
        let o = p.ozone.unwrap();
        assert!((o.cell_current_ua - 2.5).abs() < 1e-9);
        assert!((o.pump_temp_c + 1.5).abs() < 1e-9);
        assert!((o.pump_current_ma - 90.0).abs() < 1e-9);
        assert!((o.battery_v - 14.2).abs() < 1e-9);
        assert!(o.ext_voltage_v.is_none());
    }

    #[test]
    fn cfh_raw_fields() {
        let p = parse_block(b"\x000801123456ABCDEF0102F00D").unwrap();
        let c = p.cfh.unwrap();
        assert_eq!(
            (c.mirror_temp, c.optics_voltage, c.optics_temp, c.battery),
            (0x123456, 0xABCDEF, 0x0102, 0xF00D)
        );
    }

    #[test]
    fn unknown_instrument_keeps_raw_text() {
        let p = parse_block(b"\xed40010001 10790   31.7").unwrap();
        assert_eq!(p.instrument_id, 0x40);
        assert_eq!(p.chain, 1);
        assert!(p.instrument.is_none());
        assert_eq!(p.raw, "0001 10790   31.7");
        assert!(p.ozone.is_none());
    }

    #[test]
    fn mixing_ratio() {
        // 10 mPa at 100 hPa = 1000 ppbv (1 ppmv).
        assert!((ozone_mixing_ratio_ppbv(10.0, 100.0).unwrap() - 1000.0).abs() < 1e-9);
    }
}
