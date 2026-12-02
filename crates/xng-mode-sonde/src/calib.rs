//! RS41 calibration and configuration table.
//!
//! Every STATUS sub-block carries one 16-byte fragment of an 816-byte
//! table (51 fragments, index 0x00..0x32). A sonde cycles through all of
//! them, so after about 51 frames the receiver holds the whole table: the
//! sensor calibration coefficients, the sonde variant (RS41-SG / SGP /
//! SGM), firmware version, transmit frequency, burst-kill settings and a
//! few counters. Fragment 0x32 changes while the sonde flies (kill
//! countdown, launch altitude, internal temperatures), so it is replaced
//! on every reception; the others are fixed for the flight.
//!
//! Byte offsets are documented in ra-firmware (`src/rs41/rs41private.h`,
//! BSD-3-Clause, (c) einergehtnochrein) and sondedump
//! (`sonde/rs41/protocol.h`, MIT, (c) dbdexter-dev); see PROVENANCE.md.
//! Bytes 0..2 hold a CRC-16/CCITT-FALSE over bytes 2..0x320, which lets
//! the table be checked once fragments 0..49 are in.

use crate::crc::crc16;

/// Number of 16-byte fragments in the table.
pub const FRAGMENTS: usize = 51;
/// Bytes per fragment.
pub const FRAGMENT_LEN: usize = 16;
/// Table size in bytes.
pub const TABLE_LEN: usize = FRAGMENTS * FRAGMENT_LEN;
/// End of the range covered by the table CRC (fragment 0x32 is left out).
const CRC_END: usize = 0x320;

// --- byte offsets inside the table ---
const OFF_FREQUENCY: usize = 0x002;
const OFF_FIRMWARE: usize = 0x015;
const OFF_BURST_KILL_ENABLED: usize = 0x02B;
const OFF_REF_RESISTOR: usize = 0x03D; // 2 x f32 (ohm)
const OFF_REF_CAP: usize = 0x045; // 2 x f32 (pF)
const OFF_TAYLOR_T: usize = 0x04D; // 3 x f32
const OFF_CAL_T: usize = 0x059; // f32, then 6 x f32 polynomial
const OFF_CALIB_U: usize = 0x075; // 2 x f32
const OFF_MATRIX_U: usize = 0x07D; // 7 x 6 f32
const OFF_TAYLOR_TU: usize = 0x125; // 3 x f32
const OFF_CAL_TU: usize = 0x131; // f32, then 6 x f32 polynomial
const OFF_VARIANT: usize = 0x218; // 10 ASCII
const OFF_MAINBOARD: usize = 0x222; // 10 ASCII
const OFF_MAINBOARD_SERIAL: usize = 0x22C; // 9 ASCII
const OFF_PRESSURE_SERIAL: usize = 0x243; // 8 ASCII
const OFF_MATRIX_P: usize = 0x25E; // 18 x f32
const OFF_VECTOR_BP: usize = 0x2A6; // 3 x f32
const OFF_MATRIX_BT: usize = 0x2BA; // 12 x f32
const OFF_KILL_COUNTDOWN: usize = 0x320; // i16, -1 = inactive
const OFF_LAUNCH_ALTITUDE: usize = 0x322; // i16 metres

/// Temperature sensor coefficients (main air sensor, or the sensor inside
/// the humidity element).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TempCoefficients {
    /// Reference resistors (low, high), ohm.
    pub ref_ohm: [f32; 2],
    /// Resistance to temperature quadratic.
    pub taylor: [f32; 3],
    /// Resistance scale factor.
    pub scale: f32,
    /// Correction polynomial, added to the uncorrected temperature.
    pub poly: [f32; 6],
}

/// Humidity sensor coefficients.
#[derive(Debug, Clone, PartialEq)]
pub struct HumidityCoefficients {
    /// Reference capacitances (low, high), pF.
    pub ref_pf: [f32; 2],
    /// Capacitance normalization (offset, scale).
    pub calib: [f32; 2],
    /// 7 x 6 matrix over capacitance and temperature powers.
    pub matrix: [[f32; 6]; 7],
    /// Pressure correction vector.
    pub vector_bp: [f32; 3],
    /// Pressure correction matrix (3 x 4).
    pub matrix_bt: [f32; 12],
}

/// Pressure sensor (RS41-SGP) polynomial coefficients.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureCoefficients {
    pub matrix: [f32; 18],
}

/// The reassembled table for one sonde.
#[derive(Debug, Clone)]
pub struct CalibrationTable {
    bytes: [u8; TABLE_LEN],
    have: [bool; FRAGMENTS],
    /// Set once fragments 0..49 are in and their CRC matched.
    crc_checked: bool,
}

impl Default for CalibrationTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CalibrationTable {
    pub fn new() -> Self {
        Self {
            bytes: [0; TABLE_LEN],
            have: [false; FRAGMENTS],
            crc_checked: false,
        }
    }

    /// Store one fragment (from a STATUS sub-block whose CRC passed).
    /// Returns false for an out-of-range index.
    ///
    /// When fragments 0..49 are all present the table CRC is checked; on a
    /// mismatch every fragment is dropped and collection starts again, so
    /// a bad fragment can never stick for the rest of the flight.
    pub fn ingest(&mut self, index: u8, data: &[u8; FRAGMENT_LEN]) -> bool {
        let i = index as usize;
        if i >= FRAGMENTS {
            return false;
        }
        let at = i * FRAGMENT_LEN;
        if self.have[i] && self.bytes[at..at + FRAGMENT_LEN] != data[..] && i != FRAGMENTS - 1 {
            // A fragment the CRC covers changed: check the table again.
            self.crc_checked = false;
        }
        self.bytes[at..at + FRAGMENT_LEN].copy_from_slice(data);
        self.have[i] = true;
        if !self.crc_checked && self.have[..CRC_END / FRAGMENT_LEN].iter().all(|&h| h) {
            let stored = u16::from_le_bytes([self.bytes[0], self.bytes[1]]);
            if stored == crc16(&self.bytes[2..CRC_END]) {
                self.crc_checked = true;
            } else {
                self.reset();
            }
        }
        true
    }

    fn reset(&mut self) {
        self.have = [false; FRAGMENTS];
        self.crc_checked = false;
    }

    /// Fragments received so far (0..=51).
    pub fn received(&self) -> usize {
        self.have.iter().filter(|&&h| h).count()
    }

    /// True once fragments 0..49 are in and the table CRC matched.
    pub fn crc_ok(&self) -> bool {
        self.crc_checked
    }

    /// Raw table bytes (fragments not yet received read as zero).
    pub fn bytes(&self) -> &[u8; TABLE_LEN] {
        &self.bytes
    }

    /// Whether every fragment overlapping `off..off + len` is in.
    fn present(&self, off: usize, len: usize) -> bool {
        if len == 0 || off + len > TABLE_LEN {
            return false;
        }
        (off / FRAGMENT_LEN..=(off + len - 1) / FRAGMENT_LEN).all(|i| self.have[i])
    }

    fn f32s<const N: usize>(&self, off: usize) -> Option<[f32; N]> {
        if !self.present(off, 4 * N) {
            return None;
        }
        let mut out = [0f32; N];
        for (k, v) in out.iter_mut().enumerate() {
            let p = off + 4 * k;
            *v = f32::from_le_bytes(self.bytes[p..p + 4].try_into().ok()?);
        }
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    fn u16_at(&self, off: usize) -> Option<u16> {
        self.present(off, 2)
            .then(|| u16::from_le_bytes([self.bytes[off], self.bytes[off + 1]]))
    }

    fn ascii(&self, off: usize, len: usize) -> Option<String> {
        if !self.present(off, len) {
            return None;
        }
        let raw = &self.bytes[off..off + len];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(len);
        let s: String = raw[..end]
            .iter()
            .filter(|b| b.is_ascii_graphic() || **b == b' ')
            .map(|&b| b as char)
            .collect();
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Main (air) temperature sensor coefficients.
    pub fn temperature(&self) -> Option<TempCoefficients> {
        let poly: [f32; 7] = self.f32s(OFF_CAL_T)?;
        Some(TempCoefficients {
            ref_ohm: self.f32s(OFF_REF_RESISTOR)?,
            taylor: self.f32s(OFF_TAYLOR_T)?,
            scale: poly[0],
            poly: [poly[1], poly[2], poly[3], poly[4], poly[5], poly[6]],
        })
        .filter(|c| c.ref_ohm[1] != c.ref_ohm[0])
    }

    /// Coefficients of the temperature sensor inside the humidity element.
    pub fn humidity_temperature(&self) -> Option<TempCoefficients> {
        let poly: [f32; 7] = self.f32s(OFF_CAL_TU)?;
        Some(TempCoefficients {
            ref_ohm: self.f32s(OFF_REF_RESISTOR)?,
            taylor: self.f32s(OFF_TAYLOR_TU)?,
            scale: poly[0],
            poly: [poly[1], poly[2], poly[3], poly[4], poly[5], poly[6]],
        })
        .filter(|c| c.ref_ohm[1] != c.ref_ohm[0])
    }

    /// Humidity sensor coefficients.
    pub fn humidity(&self) -> Option<HumidityCoefficients> {
        let flat: [f32; 42] = self.f32s(OFF_MATRIX_U)?;
        let mut matrix = [[0f32; 6]; 7];
        for (j, row) in matrix.iter_mut().enumerate() {
            row.copy_from_slice(&flat[6 * j..6 * j + 6]);
        }
        let calib: [f32; 2] = self.f32s(OFF_CALIB_U)?;
        if calib[0] == 0.0 {
            return None;
        }
        Some(HumidityCoefficients {
            ref_pf: self.f32s(OFF_REF_CAP)?,
            calib,
            matrix,
            vector_bp: self.f32s(OFF_VECTOR_BP)?,
            matrix_bt: self.f32s(OFF_MATRIX_BT)?,
        })
    }

    /// Pressure sensor coefficients, only for variants that carry one
    /// (RS41-SGP: the variant name ends in "P").
    pub fn pressure(&self) -> Option<PressureCoefficients> {
        if !self.has_pressure_sensor()? {
            return None;
        }
        Some(PressureCoefficients {
            matrix: self.f32s(OFF_MATRIX_P)?,
        })
    }

    /// Whether this variant has a pressure sensor, once the name is known.
    pub fn has_pressure_sensor(&self) -> Option<bool> {
        self.variant().map(|v| v.ends_with('P'))
    }

    /// Sonde variant, e.g. "RS41-SG", "RS41-SGP", "RS41-SGM".
    pub fn variant(&self) -> Option<String> {
        self.ascii(OFF_VARIANT, 10)
    }

    /// Mainboard type, e.g. "RSM412".
    pub fn mainboard(&self) -> Option<String> {
        self.ascii(OFF_MAINBOARD, 10)
    }

    /// Mainboard serial number.
    pub fn mainboard_serial(&self) -> Option<String> {
        self.ascii(OFF_MAINBOARD_SERIAL, 9)
    }

    /// Pressure sensor serial number (RS41-SGP).
    pub fn pressure_sensor_serial(&self) -> Option<String> {
        self.ascii(OFF_PRESSURE_SERIAL, 8)
            .filter(|s| s.chars().any(|c| c != '0'))
    }

    /// Firmware version as stored (10000 * major + 100 * minor + patch).
    pub fn firmware_raw(&self) -> Option<u32> {
        self.present(OFF_FIRMWARE, 4).then(|| {
            u32::from_le_bytes(
                self.bytes[OFF_FIRMWARE..OFF_FIRMWARE + 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            )
        })
    }

    /// Firmware version as "major.minor.patch" (e.g. "2.02.15").
    pub fn firmware(&self) -> Option<String> {
        let v = self.firmware_raw()?;
        (v > 0).then(|| format!("{}.{:02}.{:02}", v / 10000, (v / 100) % 100, v % 100))
    }

    /// Configured transmit frequency, MHz (400 MHz + n/64 x 10 kHz).
    pub fn frequency_mhz(&self) -> Option<f64> {
        self.u16_at(OFF_FREQUENCY)
            .map(|n| 400.0 + n as f64 / 64.0 * 0.01)
    }

    /// Whether burst kill (switching off after the balloon bursts) is on.
    pub fn burst_kill_enabled(&self) -> Option<bool> {
        self.present(OFF_BURST_KILL_ENABLED, 1)
            .then(|| self.bytes[OFF_BURST_KILL_ENABLED] != 0)
    }

    /// Seconds (frames) until the sonde switches itself off, once the
    /// countdown runs (after burst, or a configured flight time); `None`
    /// while inactive.
    pub fn kill_countdown_s(&self) -> Option<u16> {
        self.u16_at(OFF_KILL_COUNTDOWN).filter(|&v| v != 0xFFFF)
    }

    /// Launch site altitude, metres (spherical Earth reference).
    pub fn launch_altitude_m(&self) -> Option<i16> {
        self.u16_at(OFF_LAUNCH_ALTITUDE).map(|v| v as i16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_with(fill: impl Fn(&mut [u8; TABLE_LEN])) -> CalibrationTable {
        let mut bytes = [0u8; TABLE_LEN];
        fill(&mut bytes);
        let crc = crc16(&bytes[2..CRC_END]);
        bytes[0..2].copy_from_slice(&crc.to_le_bytes());
        let mut t = CalibrationTable::new();
        for i in 0..FRAGMENTS {
            let frag: [u8; 16] = bytes[i * 16..i * 16 + 16].try_into().unwrap();
            t.ingest(i as u8, &frag);
        }
        t
    }

    #[test]
    fn names_and_firmware() {
        let t = table_with(|b| {
            b[OFF_VARIANT..OFF_VARIANT + 8].copy_from_slice(b"RS41-SGP");
            b[OFF_MAINBOARD..OFF_MAINBOARD + 6].copy_from_slice(b"RSM412");
            b[OFF_FIRMWARE..OFF_FIRMWARE + 4].copy_from_slice(&20215u32.to_le_bytes());
            b[OFF_FREQUENCY..OFF_FREQUENCY + 2].copy_from_slice(&22400u16.to_le_bytes());
            b[OFF_KILL_COUNTDOWN..OFF_KILL_COUNTDOWN + 2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        });
        assert!(t.crc_ok());
        assert_eq!(t.received(), FRAGMENTS);
        assert_eq!(t.variant().as_deref(), Some("RS41-SGP"));
        assert_eq!(t.has_pressure_sensor(), Some(true));
        assert_eq!(t.mainboard().as_deref(), Some("RSM412"));
        assert_eq!(t.firmware().as_deref(), Some("2.02.15"));
        assert!((t.frequency_mhz().unwrap() - 403.5).abs() < 1e-9);
        assert_eq!(t.kill_countdown_s(), None);
    }

    #[test]
    fn bad_table_crc_restarts_collection() {
        let mut t = CalibrationTable::new();
        for i in 0..50u8 {
            t.ingest(i, &[i; 16]);
        }
        assert!(!t.crc_ok());
        assert_eq!(t.received(), 0, "CRC mismatch drops every fragment");
    }

    #[test]
    fn coefficients_need_their_fragments() {
        let mut t = CalibrationTable::new();
        assert!(t.temperature().is_none());
        t.ingest(3, &[0; 16]);
        assert!(t.temperature().is_none());
    }
}
