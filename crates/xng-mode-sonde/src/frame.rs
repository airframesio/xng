//! RS41 frame / sub-block decoder.
//!
//! Decodes a de-whitened, post-FEC RS41 frame into structured fields. The
//! frame is a fixed 8-byte sync header followed by a chain of
//! `ID | LEN | DATA[LEN] | CRC16` sub-blocks. The sub-block IDs and the
//! field offsets within them are from rs1729/RS `rs41mod.c` (the `pos_*`
//! and `pck_*` defines) and the layout notes in `rs41.txt`.
//!
//! Sub-blocks (fixed positions; the chain is positionally fixed in the
//! standard frame):
//! - 0x039 `7928` STATUS:  frame#, sonde ID, battery, calibration sub-frame
//! - 0x065 `7A2A` PTU:     12 x 24-bit raw temperature/humidity/pressure
//! - 0x093 `7C1E` GPS-INFO: GPS week, time-of-week (RXM-RAW)
//! - 0x112 `7B15` GPS-POS:  ECEF position + velocity, #SVs (NAV-SOL)
//!
//! The decoder walks the chain from 0x039 rather than reading fixed
//! positions, so it also reads the blocks that only some frames carry:
//! GPS raw measurements (0x7D), XDATA (0x7E) in extended frames, the short
//! metrology block (0x7F) and the encrypted blocks (0x78, 0x80) of the
//! military RS41-SGM. Byte 0x038 says whether the frame is standard (0x0F,
//! 320 bytes) or extended (0xF0, 518 bytes). Status and GPS field meanings
//! beyond rs1729/RS follow ra-firmware `src/rs41/rs41private.h`
//! (BSD-3-Clause); see PROVENANCE.md.
//!
//! All multi-byte integers are little-endian.

use crate::crc::crc16;
use serde::{Deserialize, Serialize};

// --- sub-block positions (de-whitened frame offsets, rs1729/RS rs41mod.c) ---

/// STATUS sub-block start (pck `0x7928`).
pub const POS_STATUS: usize = 0x039;
/// Frame number (u16).
pub const POS_FRAME_NB: usize = 0x03B;
/// Sonde serial ID (8 ASCII bytes).
pub const POS_SONDE_ID: usize = 0x03D;
/// Battery voltage byte.
pub const POS_BATT: usize = 0x045;
/// Calibration sub-frame counter (0x00..0x32) then 16 config bytes.
pub const POS_CAL_DATA: usize = 0x052;

/// PTU sub-block start (pck `0x7A2A`).
pub const POS_PTU: usize = 0x065;
/// First of the 12 x 24-bit PTU raw measurements (after the 2-byte sub-header).
pub const POS_PTU_MEAS: usize = 0x067;
/// Signed-16 pressure auxiliary value (PTU offset +38 after the sub-header).
pub const POS_PTU_PAUX: usize = POS_PTU_MEAS + 38; // 0x08D

/// GPS-INFO sub-block start (pck `0x7C1E`, RXM-RAW).
pub const POS_GPS_INFO: usize = 0x093;
/// GPS full week number (u16).
pub const POS_GPS_WEEK: usize = 0x095;
/// GPS time-of-week in milliseconds (u32).
pub const POS_GPS_ITOW: usize = 0x097;

/// GPS-POS sub-block start (pck `0x7B15`, NAV-SOL).
pub const POS_GPS_POS: usize = 0x112;
/// ECEF X coordinate (i32, centimetres).
pub const POS_ECEF_X: usize = 0x114;
/// ECEF velocity (3 x i16, centimetres/second).
pub const POS_ECEF_V: usize = 0x120;
/// Number of satellites used in the navigation solution.
pub const POS_NUM_SV: usize = 0x126;

// --- sub-block packet IDs (rs1729/RS rs41mod.c pck_*) ---
pub const PCK_STATUS: u8 = 0x79;
pub const PCK_PTU: u8 = 0x7A;
pub const PCK_GPS_INFO: u8 = 0x7C;
pub const PCK_GPS_POS: u8 = 0x7B;
/// GPS raw measurements (UBX RXM-RAW style pseudoranges and Doppler).
pub const PCK_GPS_RAW: u8 = 0x7D;
/// XDATA (auxiliary instruments: ozone, frost point hygrometers, ...).
pub const PCK_XDATA: u8 = 0x7E;
/// Zero-filled padding to the end of the frame.
pub const PCK_EMPTY: u8 = 0x76;
/// Short metrology block (temperature and humidity only; RS41-SGM).
pub const PCK_PTU_SHORT: u8 = 0x7F;
/// Encrypted blocks of the military RS41-SGM.
pub const PCK_CRYPT78: u8 = 0x78;
pub const PCK_CRYPT80: u8 = 0x80;
/// Frame type byte (after the Reed-Solomon parity): standard or extended.
pub const POS_FRAME_TYPE: usize = 0x038;
pub const FRAME_TYPE_STANDARD: u8 = 0x0F;
pub const FRAME_TYPE_EXTENDED: u8 = 0xF0;

/// Standard (non-extended) RS41 frame length.
pub const STD_FRAME_LEN: usize = 320;
/// Maximum (extended / aux-xdata) RS41 frame length.
pub const MAX_FRAME_LEN: usize = 518;

// --- little-endian readers ---

fn u16le(f: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*f.get(p)?, *f.get(p + 1)?]))
}
fn u24le(f: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *f.get(p)?,
        *f.get(p + 1)?,
        *f.get(p + 2)?,
        0,
    ]))
}
fn u32le(f: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *f.get(p)?,
        *f.get(p + 1)?,
        *f.get(p + 2)?,
        *f.get(p + 3)?,
    ]))
}
fn i32le(f: &[u8], p: usize) -> Option<i32> {
    u32le(f, p).map(|v| v as i32)
}
fn i16le(f: &[u8], p: usize) -> Option<i16> {
    u16le(f, p).map(|v| v as i16)
}

/// Earth ellipsoid (WGS-84) constants used by [`ecef_to_geodetic`].
const EARTH_A: f64 = 6_378_137.0;
const EARTH_B: f64 = 6_356_752.314_245_18;

/// Convert ECEF metres to geodetic (lat°, lon°, alt m) on WGS-84.
///
/// Bowring-style closed-form solution, identical to rs1729/RS
/// `ecef2elli()`.
pub fn ecef_to_geodetic(x: f64, y: f64, z: f64) -> (f64, f64, f64) {
    let a = EARTH_A;
    let b = EARTH_B;
    let a2_b2 = a * a - b * b;
    let e2 = a2_b2 / (a * a);
    let ee2 = a2_b2 / (b * b);

    let lam = y.atan2(x);
    let p = (x * x + y * y).sqrt();
    let t = (z * a).atan2(p * b);

    let phi = (z + ee2 * b * t.sin().powi(3)).atan2(p - e2 * a * t.cos().powi(3));

    let r = a / (1.0 - e2 * phi.sin().powi(2)).sqrt();
    let alt = p / phi.cos() - r;

    (phi.to_degrees(), lam.to_degrees(), alt)
}

/// Decoded GPS position (from the NAV-SOL sub-block).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpsPos {
    /// Latitude, degrees (WGS-84).
    pub lat: f64,
    /// Longitude, degrees (WGS-84).
    pub lon: f64,
    /// Altitude above the ellipsoid, metres.
    pub alt_m: f64,
    /// Horizontal speed, m/s.
    pub speed_ms: f64,
    /// Course over ground, degrees (0 = north, clockwise).
    pub course_deg: f64,
    /// Vertical speed (climb positive), m/s.
    pub climb_ms: f64,
    /// Number of satellites used in the navigation solution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_sv: Option<u8>,
    /// Position dilution of precision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdop: Option<f32>,
    /// Speed accuracy estimate, as sent by the receiver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_acc: Option<u8>,
}

/// Decoded GPS time (from the RXM-RAW sub-block).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpsTime {
    /// Full GPS week number (weeks since 1980-01-06).
    pub week: u16,
    /// Time of week, milliseconds since Sunday 00:00 GPS.
    pub tow_ms: u32,
}

/// One satellite the receiver tracks (GPS-INFO, joined with GPS raw
/// measurements when the frame carries them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpsSat {
    /// Satellite PRN.
    pub prn: u8,
    /// Signal strength and measurement quality byte, as sent.
    pub quality: u8,
    /// Pseudorange, metres (GPS raw block).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pseudorange_m: Option<f64>,
    /// Doppler, Hz (GPS raw block).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doppler_hz: Option<i32>,
}

/// GPS raw measurement block (0x7D, often called GPS2).
struct GpsRaw {
    /// Smallest pseudorange of all channels, metres.
    min_pseudorange_m: u32,
    /// Jamming indicator (0..15), when the receiver reports it.
    jamming: Option<u8>,
    /// Automatic gain control count (0..15), when reported.
    agc: Option<u8>,
    /// Per channel: pseudorange (m) and Doppler (Hz).
    channels: Vec<(f64, i32)>,
}

/// Decoded PTU sub-block: the 12 raw 24-bit measurement channels plus the
/// per-frame calibration sub-frame.
///
/// Calibrated values need the calibration table, which arrives one
/// fragment per frame; [`crate::Rs41Session`] collects it and fills the
/// weather fields of [`Rs41Frame`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ptu {
    /// 12 raw 24-bit channels, three per sensor (sensor, low reference,
    /// high reference): [0..3] air temperature, [3..6] humidity, [6..9]
    /// humidity-sensor temperature, [9..12] pressure (RS41-SGP only).
    pub raw: [u32; 12],
    /// Signed-16 pressure module temperature, 0.01 degrees C (RS41-SGP).
    pub p_aux: i16,
    /// Calibration sub-frame counter carried in this frame (0x00..0x32).
    pub cal_index: u8,
    /// The 16 calibration/config bytes carried in this frame's sub-frame.
    pub cal_bytes: [u8; 16],
}

/// Fields of the STATUS sub-block beyond serial, frame number and battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusInfo {
    /// Flag word: bit 0 flight mode, bit 1 descending, bit 12 battery low.
    pub flags: u16,
    /// 0 on normal sondes; non-zero on the military RS41-SGM.
    pub crypto_mode: u8,
    /// Reference temperature on the circuit board, degrees C.
    pub pcb_temp_c: i8,
    /// Error flags reported by the sonde.
    pub error_flags: u16,
    /// Humidity sensor heating PWM (0..1000).
    pub heater_pwm: u16,
    /// Transmitter power level (0..7).
    pub tx_power: u8,
    /// Calibration fragment index in this frame.
    pub cal_index: u8,
    /// Highest calibration fragment index (0x32).
    pub cal_max: u8,
}

impl StatusInfo {
    pub fn flight_mode(&self) -> bool {
        self.flags & 0x0001 != 0
    }
    pub fn descending(&self) -> bool {
        self.flags & 0x0002 != 0
    }
    pub fn battery_low(&self) -> bool {
        self.flags & 0x1000 != 0
    }
}

/// A fully decoded RS41 frame.
///
/// The fields after `crc` are filled by [`crate::Rs41Session`], which keeps
/// per-sonde state (the calibration table, the flight track) across
/// frames; [`decode_frame`] alone leaves them empty. Empty fields are left
/// out of the JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Rs41Frame {
    /// Sonde serial number (e.g. "K1930293").
    pub serial: String,
    /// Frame counter.
    pub frame_num: u16,
    /// Battery voltage, volts.
    pub battery_v: f32,
    /// GPS time, when the GPS-INFO sub-block CRC checks.
    pub gps_time: Option<GpsTime>,
    /// Calendar time from POSDATETIME (0x82), already UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datetime: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_datetime: Option<String>,
    /// Position from GPS-POS or POSDATETIME.
    pub gps_pos: Option<GpsPos>,
    /// PTU measurements, when the PTU sub-block CRC checks.
    pub ptu: Option<Ptu>,
    /// Per-sub-block CRC results, for diagnostics.
    pub crc: CrcStatus,

    /// "standard" (320 bytes) or "extended" (518 bytes, room for XDATA).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_type: Option<String>,
    /// Further STATUS fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusInfo>,
    /// Satellites tracked (GPS-INFO), with raw measurements when sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gps_sats: Vec<GpsSat>,
    /// GPS raw block summary (jamming and AGC indicators).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps_raw: Option<GpsRawInfo>,
    /// XDATA instrument packets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xdata: Vec<crate::xdata::XdataPacket>,
    /// True when the frame carries encrypted blocks (RS41-SGM): position
    /// and weather cannot be decoded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypted: bool,
    /// This frame's calibration fragment (index in `status.cal_index`).
    #[serde(skip)]
    pub cal_fragment: Option<[u8; 16]>,

    // --- filled by Rs41Session ---
    /// Air temperature, degrees C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    /// Relative humidity over water, percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humidity_pct: Option<f64>,
    /// Pressure, hPa: measured on RS41-SGP, else computed from GPS
    /// altitude (see `pressure_source`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_hpa: Option<f64>,
    /// "sensor" or "computed".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_source: Option<String>,
    /// Dew point, degrees C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dewpoint_c: Option<f64>,
    /// Frost point, degrees C (air below freezing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frostpoint_c: Option<f64>,
    /// Temperature of the humidity element, degrees C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humidity_sensor_temp_c: Option<f64>,
    /// Pressure module temperature, degrees C (RS41-SGP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_sensor_temp_c: Option<f64>,
    /// Altitude in the standard atmosphere for the measured pressure, m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_altitude_m: Option<f64>,
    /// Calibration fragments collected so far, of 51.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cal_progress: Option<u8>,
    /// True once the whole calibration table passed its CRC.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cal_complete: bool,
    /// Sonde variant: "RS41-SG", "RS41-SGP", "RS41-SGM".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// Mainboard type, e.g. "RSM412".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mainboard: Option<String>,
    /// Firmware version, e.g. "2.02.15".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// Transmit frequency set in the sonde, MHz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_frequency_mhz: Option<f64>,
    /// Seconds until the sonde switches off, while its kill countdown runs
    /// (after burst, when burst kill is on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_timer_s: Option<u16>,
    /// Vertical speed smoothed over the last ~10 s of GPS fixes, m/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ascent_rate_ms: Option<f64>,
    /// "ground", "ascent", "descent".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flight_phase: Option<String>,
    /// True from the frame where the balloon burst was detected on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub burst: bool,
    /// Highest altitude reached (the burst altitude after burst), m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_alt_m: Option<f64>,
}

/// GPS raw block indicators (the per-channel measurements are joined into
/// [`Rs41Frame::gps_sats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpsRawInfo {
    pub min_pseudorange_m: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jamming: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agc: Option<u8>,
}

/// Which sub-blocks passed their CRC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CrcStatus {
    pub status: bool,
    pub ptu: bool,
    pub gps_info: bool,
    pub gps_pos: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gps_raw: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub xdata: bool,
}

/// Errors that prevent decoding a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Frame is shorter than the standard 320 bytes.
    TooShort(usize),
    /// The 8-byte sync header does not match the RS41 constant.
    BadHeader,
    /// The STATUS sub-block CRC failed (serial / frame# unreliable).
    StatusCrcFailed,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::TooShort(n) => write!(f, "frame too short: {n} bytes"),
            DecodeError::BadHeader => write!(f, "bad RS41 sync header"),
            DecodeError::StatusCrcFailed => write!(f, "STATUS sub-block CRC failed"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Data length of the frame from its type byte: 518 for an extended frame
/// that was captured in full, else 320. A damaged type byte is read as the
/// nearer of the two values.
pub fn frame_len(frame: &[u8]) -> usize {
    let extended = frame
        .get(POS_FRAME_TYPE)
        .map(|&b| (b ^ FRAME_TYPE_EXTENDED).count_ones() < (b ^ FRAME_TYPE_STANDARD).count_ones())
        .unwrap_or(false);
    if extended && frame.len() >= MAX_FRAME_LEN {
        MAX_FRAME_LEN
    } else {
        STD_FRAME_LEN
    }
}

/// One sub-block of the chain.
struct Block<'a> {
    id: u8,
    /// Absolute offset of the body in the frame.
    at: usize,
    body: &'a [u8],
    crc_ok: bool,
}

/// Walk the `ID | LEN | DATA | CRC16` chain from `start` to `end`.
fn blocks(frame: &[u8], start: usize, end: usize) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut i = start;
    while i + 4 <= end {
        let id = frame[i];
        let len = frame[i + 1] as usize;
        if len == 0 || i + 4 + len > end {
            break;
        }
        let body = &frame[i + 2..i + 2 + len];
        let crc_ok = u16le(frame, i + 2 + len) == Some(crc16(body));
        out.push(Block {
            id,
            at: i + 2,
            body,
            crc_ok,
        });
        i += len + 4;
    }
    out
}

/// Decode a de-whitened, post-FEC RS41 frame.
///
/// The STATUS sub-block (serial + frame#) must CRC-check, otherwise the
/// frame is rejected. Every other sub-block is decoded only when its own
/// CRC checks; a failing one leaves the corresponding field empty rather
/// than emitting garbage.
pub fn decode_frame(frame: &[u8]) -> Result<Rs41Frame, DecodeError> {
    if frame.len() < STD_FRAME_LEN {
        return Err(DecodeError::TooShort(frame.len()));
    }
    if frame[..8] != crate::whitening::HEADER {
        return Err(DecodeError::BadHeader);
    }
    let end = frame_len(frame);
    let chain = blocks(frame, POS_STATUS, end);

    let status_block = chain
        .first()
        .filter(|b| b.id == PCK_STATUS && b.at == POS_STATUS + 2 && b.crc_ok && b.body.len() >= 40)
        .ok_or(DecodeError::StatusCrcFailed)?;

    let mut out = Rs41Frame {
        frame_type: Some(
            if end == MAX_FRAME_LEN {
                "extended"
            } else {
                "standard"
            }
            .into(),
        ),
        ..Default::default()
    };
    out.crc.status = true;

    // STATUS: serial, frame#, battery, flags, calibration fragment.
    let s = status_block.body;
    out.frame_num = u16le(s, 0).unwrap_or(0);
    out.serial = decode_serial(&s[2..10]);
    out.battery_v = s[10] as f32 / 10.0;
    out.status = Some(StatusInfo {
        flags: u16le(s, 13).unwrap_or(0),
        crypto_mode: s[15],
        pcb_temp_c: s[16] as i8,
        error_flags: u16le(s, 17).unwrap_or(0),
        heater_pwm: u16le(s, 19).unwrap_or(0),
        tx_power: s[21],
        cal_max: s[22],
        cal_index: s[23],
    });
    let cal_index = s[23];
    let mut cal_bytes = [0u8; 16];
    cal_bytes.copy_from_slice(&s[24..40]);
    out.cal_fragment = Some(cal_bytes);

    let mut raw: Option<GpsRaw> = None;
    for b in chain.iter().skip(1) {
        match b.id {
            PCK_PTU => {
                out.crc.ptu = b.crc_ok;
                if b.crc_ok {
                    out.ptu = decode_ptu(b.body, cal_index, cal_bytes);
                }
            }
            PCK_PTU_SHORT => {
                out.crc.ptu = b.crc_ok;
                if b.crc_ok && b.body.len() >= 27 {
                    let mut body = [0u8; 42];
                    body[..27].copy_from_slice(&b.body[..27]);
                    out.ptu = decode_ptu(&body, cal_index, cal_bytes);
                }
            }
            PCK_GPS_INFO => {
                out.crc.gps_info = b.crc_ok;
                if b.crc_ok && b.body.len() >= 6 {
                    out.gps_time = Some(GpsTime {
                        week: u16le(b.body, 0).unwrap_or(0),
                        tow_ms: u32le(b.body, 2).unwrap_or(0),
                    });
                    out.gps_sats = b.body[6..]
                        .chunks_exact(2)
                        .take(12)
                        .filter(|c| c[0] != 0 && c[0] != 0xFF)
                        .map(|c| GpsSat {
                            prn: c[0],
                            quality: c[1],
                            pseudorange_m: None,
                            doppler_hz: None,
                        })
                        .collect();
                }
            }
            PCK_GPS_POS => {
                out.crc.gps_pos = b.crc_ok;
                if b.crc_ok {
                    out.gps_pos = decode_gps_pos(b.body).filter(|p| p.num_sv.is_some());
                }
            }
            PCK_GPS_RAW => {
                out.crc.gps_raw = b.crc_ok;
                if b.crc_ok {
                    raw = decode_gps_raw(b.body);
                }
            }
            PCK_XDATA => {
                out.crc.xdata = b.crc_ok;
                if b.crc_ok {
                    out.xdata.extend(crate::xdata::parse_block(b.body));
                }
            }
            PCK_CRYPT78 | PCK_CRYPT80 => out.encrypted = true,
            _ => {}
        }
    }
    if out.status.is_some_and(|s| s.crypto_mode >= 3) {
        out.encrypted = true;
    }

    // Join the raw measurements to the tracked satellites (same channel
    // order in both blocks).
    if let Some(r) = raw {
        let mut ch = 0;
        let info_slots: Vec<bool> = chain
            .iter()
            .find(|b| b.id == PCK_GPS_INFO && b.crc_ok)
            .map(|b| {
                b.body[6..]
                    .chunks_exact(2)
                    .take(12)
                    .map(|c| c[0] != 0 && c[0] != 0xFF)
                    .collect()
            })
            .unwrap_or_default();
        for (slot, used) in info_slots.iter().enumerate() {
            if !used {
                continue;
            }
            if let (Some(sat), Some(&(pr, dop))) = (out.gps_sats.get_mut(ch), r.channels.get(slot))
            {
                if pr > 0.0 {
                    sat.pseudorange_m = Some(pr);
                    sat.doppler_hz = Some(dop);
                }
            }
            ch += 1;
        }
        out.gps_raw = Some(GpsRawInfo {
            min_pseudorange_m: r.min_pseudorange_m,
            jamming: r.jamming,
            agc: r.agc,
        });
    }

    // Keep position and time together. A year byte is not a satellite count.
    if let Some((pos, utc)) = chain
        .iter()
        .filter(|b| b.id == 0x82 && b.crc_ok && b.body.len() == 0x26)
        .find_map(|b| pos_datetime(b.body))
    {
        out.gps_pos = Some(pos);
        out.datetime = Some(utc);
        out.gps_time = None;
        out.ref_datetime = Some("UTC".into());
    } else if out
        .gps_time
        .is_some_and(|t| t.week > 0 && t.tow_ms < 604_800_000)
    {
        out.ref_datetime = Some("GPS".into());
    }
    Ok(out)
}

fn pos_datetime(b: &[u8]) -> Option<(GpsPos, chrono::DateTime<chrono::Utc>)> {
    // Chrono permits an extra second at :59, but this byte is hundredths.
    if b[25] >= 100 {
        return None;
    }
    let date = chrono::NaiveDate::from_ymd_opt(u16le(b, 18)?.into(), b[20].into(), b[21].into())?;
    let utc = date.and_hms_milli_opt(
        b[22].into(),
        b[23].into(),
        b[24].into(),
        u32::from(b[25]) * 10,
    )?;
    let pos = decode_gps_pos(&b[..18])?;
    if !(-1000.0..=80000.0).contains(&pos.alt_m) {
        return None;
    }
    Some((pos, utc.and_utc()))
}

/// Sonde serial: 8 ASCII bytes, trailing NULs trimmed.
fn decode_serial(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    raw[..end].iter().map(|&b| b as char).collect()
}

fn decode_gps_pos(b: &[u8]) -> Option<GpsPos> {
    // ECEF position: 3 x i32 centimetres -> metres.
    let x = i32le(b, 0)? as f64 / 100.0;
    let y = i32le(b, 4)? as f64 / 100.0;
    let z = i32le(b, 8)? as f64 / 100.0;
    let (lat, lon, alt_m) = ecef_to_geodetic(x, y, z);

    // ECEF velocity: 3 x i16 centimetres/second -> metres/second.
    let vx = i16le(b, 12)? as f64 / 100.0;
    let vy = i16le(b, 14)? as f64 / 100.0;
    let vz = i16le(b, 16)? as f64 / 100.0;

    // ECEF velocity -> local North/East/Up.
    let phi = lat.to_radians();
    let lam = lon.to_radians();
    let vn = -vx * phi.sin() * lam.cos() - vy * phi.sin() * lam.sin() + vz * phi.cos();
    let ve = -vx * lam.sin() + vy * lam.cos();
    let vu = vx * phi.cos() * lam.cos() + vy * phi.cos() * lam.sin() + vz * phi.sin();

    let speed_ms = (vn * vn + ve * ve).sqrt();
    let mut course_deg = ve.atan2(vn).to_degrees();
    if course_deg < 0.0 {
        course_deg += 360.0;
    }

    let num_sv = b.get(18).copied();

    Some(GpsPos {
        lat,
        lon,
        alt_m,
        speed_ms,
        course_deg,
        climb_ms: vu,
        num_sv,
        speed_acc: b.get(19).copied(),
        pdop: b.get(20).map(|&p| p as f32 / 10.0),
    })
}

fn decode_gps_raw(b: &[u8]) -> Option<GpsRaw> {
    let min = u32le(b, 0)?;
    let jam = *b.get(4)?;
    let channels = b[5..]
        .chunks_exact(7)
        .take(12)
        .map(|c| {
            let delta = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64 / 256.0;
            let dop = i32::from_le_bytes([0, c[4], c[5], c[6]]) >> 8;
            let pr = if delta == 0.0 && dop == 0 {
                0.0
            } else {
                min as f64 + delta
            };
            (pr, dop)
        })
        .collect();
    Some(GpsRaw {
        min_pseudorange_m: min,
        jamming: (jam != 0xFF).then_some(jam >> 4),
        agc: (jam != 0xFF).then_some(jam & 0x0F),
        channels,
    })
}

fn decode_ptu(b: &[u8], cal_index: u8, cal_bytes: [u8; 16]) -> Option<Ptu> {
    let mut raw = [0u32; 12];
    for (i, r) in raw.iter_mut().enumerate() {
        *r = u24le(b, 3 * i)?;
    }
    let p_aux = i16le(b, 38).unwrap_or(0);
    Some(Ptu {
        raw,
        p_aux,
        cal_index,
        cal_bytes,
    })
}
