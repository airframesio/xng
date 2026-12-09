//! FIS-B graphical products (DO-358): the NEXRAD global-block radar
//! mosaics (products 63, 64), the "text with graphic overlay" family
//! (NOTAM/TFR, AIRMET, SIGMET, SUA, G-AIRMET, CWA, TRA, TMOA: products
//! 8, 11–17), and the TIS-B/ADS-R Service Status frame.
//!
//! References, both read as layout documentation and not copied:
//! * NEXRAD — dump978's `legacy/extract_nexrad.c` (block numbering, the
//!   run-length and empty-block forms). The tests require every block that
//!   program prints for the same frames; xng prints more, because the
//!   program's empty-block bitmap count is off by one (see `decode_nexrad`).
//! * Text/graphic overlays and Service Status — rand-projects/fisb-decode
//!   `fisb/level0/apdu_twgo.py`, `service_status_frame.py` (record headers,
//!   overlay geometry options, the 6- and 14-byte vertex forms).

use crate::dlac;
use serde::Serialize;

// ---------------------------------------------------------------- NEXRAD

/// Bins per global block: 32 west→east by 4 north→south.
pub const NEXRAD_BINS: usize = 128;
const BLOCKS_PER_RING: u32 = 450;
/// First block number at 60° latitude; from there blocks are twice as wide
/// and only even numbers are used.
const BLOCK_THRESHOLD: u32 = 405_000;

/// One 32×4-bin block of a radar mosaic.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NexradBlock {
    pub block_number: u32,
    /// North edge, degrees (negative south).
    pub north: f64,
    /// West edge, degrees, −180..180.
    pub west: f64,
    /// Block height and width in degrees (a bin is height/4 by width/32).
    pub height: f64,
    pub width: f64,
    /// 128 intensity digits (0–7), west→east then north→south. Absent for
    /// an empty block: every bin is then `fill`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bins: Option<String>,
}

/// A NEXRAD global-block APDU (product 63 regional, 64 CONUS).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Nexrad {
    /// `"regional"` (63) or `"conus"` (64).
    pub coverage: &'static str,
    /// 0 high, 1 medium (bins 5× larger), 2 low resolution (9×).
    pub scale: u8,
    /// True for the run-length form (one block with data); false for the
    /// empty-block form (a run of blocks with no echoes).
    pub rle: bool,
    /// Intensity of every bin of an empty block: 0 for regional, 1 for
    /// CONUS (dump978's reading of the two products).
    pub fill: u8,
    pub blocks: Vec<NexradBlock>,
}

fn block_geometry(block_number: u32, south: bool, scale: u8) -> NexradBlock {
    let factor = match scale {
        1 => 5.0,
        2 => 9.0,
        _ => 1.0,
    };
    let wide = block_number >= BLOCK_THRESHOLD;
    let bn = if wide {
        block_number & !1
    } else {
        block_number
    };
    // Arcminutes: a ring is 4' tall, a block 48' wide (96' from 60°).
    let ring = (bn / BLOCKS_PER_RING) as f64 * 4.0;
    let mut west = (bn % BLOCKS_PER_RING) as f64 * 48.0 / 60.0;
    if west >= 180.0 {
        west -= 360.0;
    }
    let north = if south { -ring } else { ring + 4.0 };
    NexradBlock {
        block_number,
        north: north / 60.0,
        west,
        height: 4.0 * factor / 60.0,
        width: if wide { 96.0 } else { 48.0 } * factor / 60.0,
        bins: None,
    }
}

/// Decode a product 63/64 APDU payload.
pub fn decode_nexrad(product_id: u32, data: &[u8]) -> Option<Nexrad> {
    if data.len() < 4 {
        return None;
    }
    let rle = data[0] & 0x80 != 0;
    let south = data[0] & 0x40 != 0;
    let scale = (data[0] & 0x30) >> 4;
    let block_number = (((data[0] & 0x0f) as u32) << 16) | ((data[1] as u32) << 8) | data[2] as u32;
    let conus = product_id == 64;
    let mut blocks = Vec::new();
    if rle {
        // Each octet: run length − 1 (5 bits), intensity (3 bits).
        let mut bins = String::with_capacity(NEXRAD_BINS);
        for &b in &data[3..] {
            let run = (b >> 3) as usize + 1;
            let digit = (b'0' + (b & 7)) as char;
            bins.extend(std::iter::repeat_n(digit, run));
            if bins.len() > NEXRAD_BINS {
                return None;
            }
        }
        if bins.len() != NEXRAD_BINS {
            return None;
        }
        let mut block = block_geometry(block_number, south, scale);
        block.bins = Some(bins);
        blocks.push(block);
    } else {
        // Empty-block form: the header block is empty, and a bitmap marks
        // further empty blocks to its east, on the same ring of latitude.
        // The low nibble of the fourth octet counts the bitmap octets that
        // FOLLOW it (its own high nibble is the first four bits), so the
        // payload is 4 + len octets: true of all 200 such APDUs in
        // dump978's sample. dump978's legacy extract_nexrad reads the
        // count as including the fourth octet, which drops the last bitmap
        // octet and, when the count is 0, the header block itself.
        let len = (data[3] & 0x0f) as usize;
        if 4 + len > data.len() {
            return None;
        }
        // From 60° a block is two numbers wide and only even numbers are
        // used, so a ring of 450 numbers holds 225 blocks.
        let wide = block_number >= BLOCK_THRESHOLD;
        let step = if wide { 2 } else { 1 };
        let row_start = block_number - block_number % BLOCKS_PER_RING;
        let row_size = BLOCKS_PER_RING / step;
        let row_offset = (block_number - row_start) / step;
        for i in 0..=len {
            // Bit 3 of the shared octet stands for the header block itself.
            let bits = if i == 0 { (data[3] & 0xf0) | 0x08 } else { data[3 + i] };
            for j in 0..8u32 {
                if bits & (1 << j) != 0 {
                    let x = (row_offset + 8 * i as u32 + j - 3) % row_size;
                    blocks.push(block_geometry(row_start + x * step, south, scale));
                }
            }
        }
    }
    Some(Nexrad {
        coverage: if conus { "conus" } else { "regional" },
        scale,
        rle,
        fill: conus as u8,
        blocks,
    })
}

// ------------------------------------------------- text + graphic overlay

/// Products that use the text-with-graphic-overlay payload.
pub fn is_overlay_product(product_id: u32) -> bool {
    matches!(product_id, 8 | 11..=17)
}

/// A text record: the report as broadcast.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OverlayText {
    pub report_number: u32,
    /// Two-digit year the report was issued.
    pub report_year: u32,
    /// False when the report is cancelled (no text follows).
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A date/time of applicability; fields the record does not carry are absent.
#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct OverlayTime {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u8>,
    pub hour: u8,
    pub minute: u8,
}

/// One vertex of an overlay shape.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum OverlayVertex {
    /// Polygon, polyline or point vertex.
    Point {
        lat: f64,
        lon: f64,
        altitude_ft: u32,
    },
    /// Circular (or elliptical) prism: bottom and top centres, radii in NM.
    Prism {
        lat_bottom: f64,
        lon_bottom: f64,
        lat_top: f64,
        lon_top: f64,
        bottom_ft: u32,
        top_ft: u32,
        r_major_nm: f64,
        r_minor_nm: f64,
        alpha: u8,
    },
}

/// A graphic record: one shape (TFR ring, AIRMET polygon, …) of a report.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OverlayGraphic {
    pub report_number: u32,
    pub report_year: u32,
    /// Which shape of the report this is (1-based).
    pub overlay_record_id: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub object_element: u8,
    pub object_type: u8,
    pub object_status: u8,
    /// `"polygon"`, `"prism"`, `"point"`, `"polyline"`, or `"none"`.
    pub geometry: &'static str,
    /// Altitudes are `"msl"` or `"agl"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude_reference: Option<&'static str>,
    /// The raw overlay geometry option (DO-358 Table: 3/4 polygon, 7/8
    /// circular prism, 9/10 point, 11/12 polyline; odd MSL, even AGL).
    pub geometry_option: u8,
    pub overlay_operator: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<OverlayTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<OverlayTime>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vertices: Vec<OverlayVertex>,
}

/// A decoded text-with-graphic-overlay payload.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Overlay {
    /// 2 = text records, 8 = graphic records.
    pub record_format: u8,
    pub product_version: u8,
    /// Location identifier the records belong to (may be blank).
    pub location: String,
    pub record_reference_point: u8,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub text_records: Vec<OverlayText>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub graphic_records: Vec<OverlayGraphic>,
}

fn clean_dlac(bytes: &[u8]) -> String {
    dlac::decode_dlac(bytes)
        .chars()
        .filter(|c| !matches!(c, '\u{03}' | '\u{1a}' | '\u{1e}' | '\0'))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Decode a product 8 / 11–17 APDU payload (not segmented).
pub fn decode_overlay(product_id: u32, data: &[u8]) -> Option<Overlay> {
    if data.len() < 6 {
        return None;
    }
    let record_format = data[0] >> 4;
    let record_count = (data[1] >> 4) as usize;
    let mut overlay = Overlay {
        record_format,
        product_version: data[0] & 0x0f,
        location: clean_dlac(&data[2..5]).trim().to_string(),
        record_reference_point: data[5],
        text_records: Vec::new(),
        graphic_records: Vec::new(),
    };
    let body = &data[6..];
    match record_format {
        2 => overlay.text_records = text_records(body, record_count),
        8 => overlay.graphic_records = graphic_records(body, record_count, product_id),
        _ => {}
    }
    Some(overlay)
}

fn text_records(ba: &[u8], count: usize) -> Vec<OverlayText> {
    let mut out = Vec::new();
    let mut ros = 0usize;
    for _ in 0..count {
        if ros + 5 > ba.len() {
            break;
        }
        let len = ((ba[ros] as usize) << 8) | ba[ros + 1] as usize;
        if len < 5 {
            break;
        }
        // A record can run past this APDU only if the product is segmented,
        // which the caller does not hand us; clamp to what is here.
        let end = (ros + len).min(ba.len());
        let active = ba[ros + 4] & 0x04 != 0;
        out.push(OverlayText {
            report_number: ((ba[ros + 2] as u32) << 6) | (ba[ros + 3] >> 2) as u32,
            report_year: (((ba[ros + 3] & 0x03) as u32) << 5) | (ba[ros + 4] >> 3) as u32,
            active,
            text: active.then(|| clean_dlac(&ba[ros + 5..end])),
        });
        ros += len;
    }
    out
}

fn overlay_time(ba: &[u8], ros: &mut usize, format: u8) -> Option<OverlayTime> {
    let n = match format {
        1 => 4,
        2 => 3,
        3 => 2,
        _ => return Some(OverlayTime::default()).filter(|_| false),
    };
    let f = ba.get(*ros..*ros + n)?;
    *ros += n;
    Some(match format {
        1 => OverlayTime {
            month: Some(f[0]),
            day: Some(f[1]),
            hour: f[2],
            minute: f[3],
        },
        2 => OverlayTime {
            month: None,
            day: Some(f[0]),
            hour: f[1],
            minute: f[2],
        },
        _ => OverlayTime {
            month: None,
            day: None,
            hour: f[0],
            minute: f[1],
        },
    })
}

fn wrap(lon: f64, lat: f64) -> (f64, f64) {
    let lon = if lon > 180.0 { lon - 360.0 } else { lon };
    let lat = if lat > 90.0 { lat - 180.0 } else { lat };
    ((lon * 1e6).round() / 1e6, (lat * 1e6).round() / 1e6)
}

fn graphic_records(ba: &[u8], count: usize, product_id: u32) -> Vec<OverlayGraphic> {
    let mut out = Vec::new();
    let mut os = 0usize;
    for _ in 0..count {
        match graphic_record(ba, os, product_id) {
            Some((rec, len)) if len > 0 => {
                out.push(rec);
                os += len;
            }
            _ => break,
        }
    }
    out
}

fn graphic_record(ba: &[u8], os: usize, product_id: u32) -> Option<(OverlayGraphic, usize)> {
    let h = ba.get(os..os + 5)?;
    let record_len = ((h[0] as usize) << 2) | (h[1] >> 6) as usize;
    // Everything of this record lies inside its declared length; a record
    // that claims a vertex it has no room for is dropped, not filled from
    // the record after it.
    let ba = ba.get(..os + record_len)?;
    let report_number = (((h[1] & 0x3f) as u32) << 8) | h[2] as u32;
    let report_year = (h[3] >> 1) as u32;
    let overlay_record_id = ((h[4] & 0x1e) >> 1) + 1;
    let label_flag = h[4] & 0x01 != 0;
    let mut ros = os + 5;
    let label = if label_flag {
        let l = clean_dlac(ba.get(ros..ros + 9)?);
        ros += 9;
        Some(l)
    } else {
        ros += 2; // numeric object label, unused by the current products
        None
    };
    let b = *ba.get(ros)?;
    let qual_flag = b & 0x40 != 0;
    let param_flag = b & 0x20 != 0;
    let object_element = b & 0x1f;
    let b = *ba.get(ros + 1)?;
    let (object_type, object_status) = (b >> 4, b & 0x0f);
    ros += 2;
    if product_id == 14 && qual_flag {
        ros += 3;
    }
    if param_flag {
        ros += 2;
    }
    let b = *ba.get(ros)?;
    let applicability = b >> 6;
    let time_format = (b >> 4) & 0x03;
    let geometry_option = b & 0x0f;
    let b = *ba.get(ros + 1)?;
    let overlay_operator = b >> 6;
    let vertex_count = if geometry_option != 0 {
        (b & 0x3f) as usize + 1
    } else {
        0
    };
    ros += 2;
    let start = if applicability & 1 != 0 {
        overlay_time(ba, &mut ros, time_format)
    } else {
        None
    };
    let stop = if applicability & 2 != 0 {
        overlay_time(ba, &mut ros, time_format)
    } else {
        None
    };

    let (geometry, reference) = match geometry_option {
        3 => ("polygon", Some("msl")),
        4 => ("polygon", Some("agl")),
        7 => ("prism", Some("msl")),
        8 => ("prism", Some("agl")),
        9 => ("point", Some("agl")),
        10 => ("point", Some("msl")),
        11 => ("polyline", Some("msl")),
        12 => ("polyline", Some("agl")),
        0 => ("none", None),
        _ => ("unknown", None),
    };
    let mut vertices = Vec::with_capacity(vertex_count);
    for _ in 0..vertex_count {
        match geometry_option {
            7 | 8 => {
                let v = ba.get(ros..ros + 14)?;
                ros += 14;
                let g = 360.0 / (1u32 << 18) as f64;
                let lon_b = ((v[0] as u32) << 10) | ((v[1] as u32) << 2) | (v[2] >> 6) as u32;
                let lat_b =
                    (((v[2] & 0x3f) as u32) << 12) | ((v[3] as u32) << 4) | (v[4] >> 4) as u32;
                let lon_t =
                    (((v[4] & 0x0f) as u32) << 14) | ((v[5] as u32) << 6) | (v[6] >> 2) as u32;
                let lat_t = (((v[6] & 0x03) as u32) << 16) | ((v[7] as u32) << 8) | v[8] as u32;
                let (lon_bottom, lat_bottom) = wrap(lon_b as f64 * g, lat_b as f64 * g);
                let (lon_top, lat_top) = wrap(lon_t as f64 * g, lat_t as f64 * g);
                let r_major = (((v[10] & 0x03) as u32) << 7) | (v[11] >> 1) as u32;
                let r_minor = (((v[11] & 0x01) as u32) << 8) | v[12] as u32;
                vertices.push(OverlayVertex::Prism {
                    lat_bottom,
                    lon_bottom,
                    lat_top,
                    lon_top,
                    bottom_ft: (v[9] >> 1) as u32 * 500,
                    top_ft: ((((v[9] & 0x01) as u32) << 6) | (v[10] >> 2) as u32) * 500,
                    r_major_nm: (r_major as f64 * 2.0).round() / 10.0,
                    r_minor_nm: (r_minor as f64 * 2.0).round() / 10.0,
                    alpha: v[13],
                });
            }
            3 | 4 | 9..=12 => {
                let v = ba.get(ros..ros + 6)?;
                ros += 6;
                let g = 360.0 / (1u32 << 19) as f64;
                let lon = ((v[0] as u32) << 11) | ((v[1] as u32) << 3) | (v[2] >> 5) as u32;
                let lat =
                    (((v[2] & 0x1f) as u32) << 14) | ((v[3] as u32) << 6) | (v[4] >> 2) as u32;
                let (lon, lat) = wrap(lon as f64 * g, lat as f64 * g);
                let alt = (((v[4] & 0x03) as u32) << 8) | v[5] as u32;
                vertices.push(OverlayVertex::Point {
                    lat,
                    lon,
                    altitude_ft: alt * 100,
                });
            }
            _ => return None, // a vertex form this decoder does not know
        }
    }
    Some((
        OverlayGraphic {
            report_number,
            report_year,
            overlay_record_id,
            label,
            object_element,
            object_type,
            object_status,
            geometry,
            altitude_reference: reference,
            geometry_option,
            overlay_operator,
            start,
            stop,
            vertices,
        },
        record_len,
    ))
}

// -------------------------------------------------------- service status

/// One aircraft named in a TIS-B/ADS-R Service Status frame (info frame
/// type 15): the ground station is sending traffic for this client.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ServiceStatusEntry {
    /// 24-bit address, 6 hex digits.
    pub address: String,
    pub address_qualifier: u8,
    /// Raw service bits (high nibble of the entry's first octet).
    pub services: u8,
}

pub fn decode_service_status(data: &[u8]) -> Vec<ServiceStatusEntry> {
    data.chunks_exact(4)
        .map(|c| ServiceStatusEntry {
            address: format!("{:02x}{:02x}{:02x}", c[1], c[2], c[3]),
            address_qualifier: c[0] & 0x07,
            services: c[0] >> 4,
        })
        .collect()
}
