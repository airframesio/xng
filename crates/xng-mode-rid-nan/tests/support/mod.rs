//! A small pcap + radiotap reader for this crate's corpus tests and the
//! `nan_pcap` example. Classic pcap only (either byte order, micro- or
//! nanosecond), link types 127 (radiotap) and 105 (bare 802.11). xng's
//! own capture path is `xng-wifi`; this exists so the NAN decoder can be
//! tested against captures on its own.
#![allow(dead_code)]

/// One 802.11 frame from a capture.
pub struct CapFrame {
    /// 1-based packet number, as Wireshark shows it.
    pub number: usize,
    pub ts_sec: u32,
    pub ts_frac: u32,
    /// MPDU from Frame Control, FCS removed when radiotap says it was there.
    pub mpdu: Vec<u8>,
    pub frequency_hz: Option<u64>,
    pub rate_kbps: Option<u32>,
    pub signal_dbm: Option<i8>,
}

pub fn read_pcap(data: &[u8]) -> Result<Vec<CapFrame>, String> {
    if data.len() < 24 {
        return Err("not a pcap file".into());
    }
    let magic = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let be = match magic {
        0xA1B2C3D4 | 0xA1B23C4D => false,
        0xD4C3B2A1 | 0x4D3CB2A1 => true,
        _ => return Err(format!("unsupported capture magic {magic:#010x} (classic pcap only)")),
    };
    let u32at = |o: usize| {
        let b: [u8; 4] = data[o..o + 4].try_into().unwrap();
        if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    };
    let linktype = u32at(20);
    if linktype != 127 && linktype != 105 {
        return Err(format!("unsupported link type {linktype}"));
    }
    let mut out = Vec::new();
    let mut off = 24;
    let mut number = 0;
    while off + 16 <= data.len() {
        let (ts_sec, ts_frac, caplen) = (u32at(off), u32at(off + 4), u32at(off + 8) as usize);
        off += 16;
        if off + caplen > data.len() {
            break;
        }
        let pkt = &data[off..off + caplen];
        off += caplen;
        number += 1;
        let mut f = CapFrame {
            number,
            ts_sec,
            ts_frac,
            mpdu: Vec::new(),
            frequency_hz: None,
            rate_kbps: None,
            signal_dbm: None,
        };
        if linktype == 127 {
            let Some(rt) = radiotap(pkt) else { continue };
            f.frequency_hz = rt.freq_mhz.map(|m| m as u64 * 1_000_000);
            f.rate_kbps = rt.rate_500k.map(|r| r as u32 * 500);
            f.signal_dbm = rt.signal_dbm;
            let mut body = &pkt[rt.len..];
            if rt.fcs_at_end && body.len() >= 4 {
                body = &body[..body.len() - 4];
            }
            f.mpdu = body.to_vec();
        } else {
            f.mpdu = pkt.to_vec();
        }
        out.push(f);
    }
    Ok(out)
}

struct Radiotap {
    len: usize,
    fcs_at_end: bool,
    rate_500k: Option<u8>,
    freq_mhz: Option<u16>,
    signal_dbm: Option<i8>,
}

/// Read the radiotap fields up to the antenna signal (bits 0-5).
fn radiotap(p: &[u8]) -> Option<Radiotap> {
    if p.len() < 8 || p[0] != 0 {
        return None;
    }
    let len = u16::from_le_bytes([p[2], p[3]]) as usize;
    if len > p.len() || len < 8 {
        return None;
    }
    let present = u32::from_le_bytes(p[4..8].try_into().unwrap());
    // Skip any extended presence words.
    let mut o = 8;
    let mut w = present;
    while w & 0x8000_0000 != 0 {
        if o + 4 > len {
            return None;
        }
        w = u32::from_le_bytes(p[o..o + 4].try_into().unwrap());
        o += 4;
    }
    let mut rt = Radiotap { len, fcs_at_end: false, rate_500k: None, freq_mhz: None, signal_dbm: None };
    // (bit, size, alignment) of the leading fields.
    for (bit, size, align) in [(0, 8, 8), (1, 1, 1), (2, 1, 1), (3, 4, 2), (4, 2, 2), (5, 1, 1)] {
        if present & (1 << bit) == 0 {
            continue;
        }
        o = o.div_ceil(align) * align;
        if o + size > len {
            return Some(rt);
        }
        match bit {
            1 => rt.fcs_at_end = p[o] & 0x10 != 0,
            2 => rt.rate_500k = Some(p[o]),
            3 => rt.freq_mhz = Some(u16::from_le_bytes([p[o], p[o + 1]])),
            5 => rt.signal_dbm = Some(p[o] as i8),
            _ => {}
        }
        o += size;
    }
    Some(rt)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_default()
}

/// One NAN frame in the column layout of `bench/rid-nan/tshark-ref.sh`:
/// number, subtype, sa, da, bssid, service ids, instance ids, service
/// control, service info, extension control, update indicator, master
/// preference. Where a frame has several descriptors, the single-valued
/// columns hold the last one's value, as the tshark script does.
pub fn tsv_line(
    number: usize,
    hdr: &xng_mode_rid_nan::MgmtHeader,
    nan: &xng_mode_rid_nan::NanFrame,
) -> String {
    use xng_mode_rid_nan::{mac_string, Attribute};
    let mut service_ids = Vec::new();
    let mut instance_ids = Vec::new();
    let (mut sc, mut info, mut ctr, mut upd, mut pref) = (None, None, None, None, None);
    for a in &nan.attributes {
        match a {
            Attribute::ServiceIdList(ids) => service_ids.extend(ids.iter().map(|i| hex(i))),
            Attribute::ServiceDescriptor(s) => {
                service_ids.push(hex(&s.service_id));
                instance_ids.push(s.instance_id.to_string());
                sc = Some(s.control);
                info = s.service_info.as_deref().map(hex);
            }
            Attribute::ServiceDescriptorExt(e) => {
                instance_ids.push(e.instance_id.to_string());
                ctr = Some(e.control);
                upd = e.service_update_indicator;
            }
            Attribute::MasterIndication { master_preference, .. } => pref = Some(*master_preference),
            _ => {}
        }
    }
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        number,
        hdr.subtype,
        mac_string(&hdr.addr2),
        mac_string(&hdr.addr1),
        mac_string(&hdr.addr3),
        service_ids.join(","),
        instance_ids.join(","),
        opt(sc),
        info.unwrap_or_default(),
        opt(ctr),
        opt(upd),
        opt(pref),
    )
}
