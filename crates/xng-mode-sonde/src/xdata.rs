//! RS41 XDATA: data from auxiliary instruments daisy-chained to the
//! sonde's serial port (ozone sondes, frost point hygrometers, backscatter
//! and particle sensors), carried in the extended frame's 0x7E block.
//!
//! The block body is one byte (not used here) followed by ASCII: two hex
//! digits of instrument type, two hex digits of position in the chain,
//! then the instrument's own fields. Every packet is passed on with its
//! type, chain position and raw text; OIF411 ozone measurement packets are
//! also decoded (pump temperature, cell current, battery and pump current),
//! following the Vaisala ozone sounding guide's field layout as also read
//! by sondedump (MIT). Other instruments are identified by name only.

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
    /// Decoded ozone measurement (OIF411).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ozone: Option<Ozone>,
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
    /// External voltage, volts.
    pub ext_voltage_v: f64,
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
        0x01 | 0x05 => "OIF411",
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
        ext_voltage_v,
        partial_pressure_mpa: ozone_partial_pressure_mpa(
            cell_current_ua,
            pump_temp_c + 273.15,
            DEFAULT_OZONE_FLOW_S_PER_100ML,
        ),
        mixing_ratio_ppbv: None,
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
    let ozone = (name == Some("OIF411"))
        .then(|| parse_oif411(&fields))
        .flatten();
    Some(XdataPacket {
        instrument_id,
        instrument: name.map(str::to_string),
        chain,
        raw: fields,
        ozone,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oif411_measurement() {
        // Pump 25.60 C, 2.5 uA, 14.0 V, 100 mA, 14.4 V.
        let body = b"\x0001010A003D0908C06490";
        let p = parse_block(body).unwrap();
        assert_eq!(p.instrument_id, 1);
        assert_eq!(p.chain, 1);
        assert_eq!(p.instrument.as_deref(), Some("OIF411"));
        let o = p.ozone.unwrap();
        assert!((o.pump_temp_c - 25.6).abs() < 1e-9);
        assert!((o.cell_current_ua - 2.50000).abs() < 1e-9);
        assert!((o.battery_v - 14.0).abs() < 1e-9);
        assert!((o.pump_current_ma - 100.0).abs() < 1e-9);
        assert!((o.ext_voltage_v - 14.4).abs() < 1e-9);
        // 4.307e-3 * 2.5 * 298.75 * 28.5 = 91.68 mPa
        assert!((o.partial_pressure_mpa - 91.68).abs() < 0.01);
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
