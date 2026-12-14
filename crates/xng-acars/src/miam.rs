//! MIAM (Media Independent Aircraft Messaging, ARINC 841) — ported from
//! MIT-licensed libacars (miam.c / miam-core.c; see PROVENANCE.md).
//!
//! MIAM rides on ACARS label MA. The first text character selects the
//! ACARS Convergence Function frame: 'T' single transfer (a complete
//! MIAM CORE PDU), 'F'/'K'/'S'/'A'/'Y'/'X' file-transfer signalling.
//! CORE PDUs carry a base85-armored header and body around a '|'
//! delimiter; DEFLATE-compressed bodies are inflated (raw stream, as
//! libacars inflates with windowBits −15).

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum MiamFrame {
    SingleTransfer(CorePdu),
    FileTransferReq { file_id: u16, file_size: u32 },
    FileTransferAccept { file_id: u16, segment_size: u8 },
    FileSegment {
        file_id: u16,
        segment_id: u16,
        /// CORE-PDU text fragment carried by this segment.
        payload: String,
    },
    FileTransferAbort { file_id: u16, reason: u8 },
    XoffInd { file_id: Option<u16> },
    XonInd { file_id: Option<u16> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CorePdu {
    pub version: u8,
    pub pdu_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub msg_num: Option<u8>,
    /// Ack PDUs (v1): result code (0 = accepted) and the CRC-32 of the
    /// acknowledged message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_result: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acked_crc: Option<u32>,
    /// Registration without the dots it is padded with (`..B-LXM`), v1 only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// ACARS label and sublabel of the message inside (ACARS app types).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sublabel: Option<String>,
    /// CRC of the uncompressed body as sent (CRC-32 ARINC 665 in v1,
    /// CRC-16 in v2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc: Option<u32>,
    /// Whether the body matches `crc`; `None` when there is no body. A
    /// PDU received cut short never matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc_ok: Option<bool>,
    /// False when the v1 header announces more bytes than arrived. What
    /// inflated is still what was sent, but the last field may be cut.
    pub complete: bool,
    pub compressed: bool,
    /// Inner content when it decodes as text (often an embedded ACARS
    /// message or XML document).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Inner content length in bytes (text or binary).
    pub data_len: usize,
    /// Compression as sent (v1: 0 none, 1 deflate; v2: 0 none, 1 deflate,
    /// 2 LZMA).
    pub compression: u8,
    /// Body of an application that is not an ACARS label (`0TU`, `2OO`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application: Option<Box<crate::miam_apps::MiamApplication>>,
}

/// Parse a label-MA ACARS text as MIAM. `None` = not MIAM.
pub fn parse(text: &str) -> Option<MiamFrame> {
    let (first, rest) = {
        let mut ch = text.chars();
        (ch.next()?, ch.as_str())
    };
    let num = |s: &str, n: usize| -> Option<u32> { s.get(..n)?.parse().ok() };
    match first {
        'T' if matches!(rest.as_bytes(), [b'A' | b'B' | b'.' | b'-', b'A' | b'B', ..]) => {
            base41_single_transfer(rest).map(MiamFrame::SingleTransfer)
        }
        'T' => core_pdu(rest).map(MiamFrame::SingleTransfer),
        'F' => Some(MiamFrame::FileTransferReq {
            file_id: num(rest, 3)? as u16,
            file_size: num(&rest[3..], 6)?,
        }),
        'K' => Some(MiamFrame::FileTransferAccept {
            file_id: num(rest, 3)? as u16,
            segment_size: {
                let c = rest.as_bytes().get(3).copied()?;
                match c {
                    b'0'..=b'9' => c - b'0',
                    b'A'..=b'F' => c - b'A' + 10,
                    _ => return None,
                }
            },
        }),
        'S' => Some(MiamFrame::FileSegment {
            file_id: num(rest, 3)? as u16,
            segment_id: num(&rest[3..], 3)? as u16,
            payload: rest.get(6..)?.to_string(),
        }),
        'A' => Some(MiamFrame::FileTransferAbort {
            file_id: num(rest, 3)? as u16,
            reason: num(&rest[3..], 1)? as u8,
        }),
        'Y' => Some(MiamFrame::XoffInd { file_id: num(rest, 3).map(|v| v as u16) }),
        'X' => Some(MiamFrame::XonInd { file_id: num(rest, 3).map(|v| v as u16) }),
        _ => None,
    }
}

/// Reassembles multi-message MIAM file transfers (libacars semantics:
/// the FileTransferReq registers file id + size; segments numbered
/// from 1 carry CORE-PDU text fragments; the combined text parses as a
/// CORE PDU once the declared size is reached).
pub struct FileReassembler {
    pending: std::collections::HashMap<(String, u16), FileEntry>,
}

struct FileEntry {
    expected: usize,
    parts: std::collections::BTreeMap<u16, String>,
    time: f64,
}

const FILE_TIMEOUT_SECS: f64 = 600.0;

impl FileReassembler {
    pub fn new() -> Self {
        Self { pending: std::collections::HashMap::new() }
    }

    /// Offer a label-MA message text; returns the completed CORE PDU
    /// when a file transfer finishes.
    pub fn push(&mut self, tail: &str, text: &str, now: f64) -> Option<CorePdu> {
        self.pending.retain(|_, e| now - e.time < FILE_TIMEOUT_SECS);
        match parse(text)? {
            MiamFrame::FileTransferReq { file_id, file_size } => {
                self.pending.insert(
                    (tail.to_owned(), file_id),
                    FileEntry {
                        expected: file_size as usize,
                        parts: Default::default(),
                        time: now,
                    },
                );
                None
            }
            MiamFrame::FileTransferAbort { file_id, .. } => {
                self.pending.remove(&(tail.to_owned(), file_id));
                None
            }
            MiamFrame::FileSegment { file_id, segment_id, payload } => {
                let e = self.pending.get_mut(&(tail.to_owned(), file_id))?;
                e.parts.insert(segment_id, payload);
                e.time = now;
                let total: usize = e.parts.values().map(|p| p.len()).sum();
                if total < e.expected {
                    return None;
                }
                // Contiguous from segment 1.
                let contiguous = e
                    .parts
                    .keys()
                    .copied()
                    .zip(1u16..)
                    .all(|(have, want)| have == want);
                if !contiguous {
                    return None;
                }
                let combined: String =
                    e.parts.values().map(String::as_str).collect();
                self.pending.remove(&(tail.to_owned(), file_id));
                core_pdu(&combined)
            }
            _ => None,
        }
    }
}

impl Default for FileReassembler {
    fn default() -> Self {
        Self::new()
    }
}

/// base85 with '!' (0x21) zero digit and 'z' shorthand for an all-zero
/// word; 5 chars → 4 bytes, big-endian.
/// A short last group (a frame received cut short) is completed with
/// 'u' and gives one byte less than its characters (the Adobe rule).
fn base85_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 5 * 4 + 8);
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'z' {
            out.extend_from_slice(&[0, 0, 0, 0]);
            i += 1;
            continue;
        }
        let n = (b.len() - i).min(5);
        if n < 2 {
            break; // one character carries no whole byte
        }
        let mut v: u64 = 0;
        for k in 0..5 {
            let d = if k < n { b[i + k] } else { b'u' };
            if !(0x21..0x21 + 85).contains(&d) {
                return None;
            }
            v = v * 85 + (d - 0x21) as u64;
        }
        // A completed short group may run past 32 bits; its kept bytes are
        // the high ones either way.
        if n == 5 && v > u32::MAX as u64 {
            return None;
        }
        let keep = if n == 5 { 4 } else { n - 1 };
        out.extend_from_slice(&(v.min(u32::MAX as u64) as u32).to_be_bytes()[..keep]);
        i += n;
    }
    Some(out)
}

/// Inflates a raw deflate stream; the flag says whether the stream ended.
/// A stream cut short gives the bytes written before the cut.
fn inflate_raw(input: &[u8]) -> (Vec<u8>, bool) {
    use miniz_oxide::inflate::core::{decompress, inflate_flags, DecompressorOxide};
    use miniz_oxide::inflate::TINFLStatus;
    let mut d = DecompressorOxide::new();
    let mut out = vec![0u8; (input.len() * 4).max(256)];
    let (mut in_pos, mut out_pos) = (0, 0);
    loop {
        let (status, read, written) = decompress(
            &mut d,
            &input[in_pos..],
            &mut out,
            out_pos,
            inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        );
        in_pos += read;
        out_pos += written;
        match status {
            TINFLStatus::Done => {
                out.truncate(out_pos);
                return (out, true);
            }
            TINFLStatus::HasMoreOutput if out.len() < (1 << 20) => {
                let n = out.len() * 2;
                out.resize(n, 0);
            }
            _ => {
                out.truncate(out_pos);
                return (out, false);
            }
        }
    }
}

/// CRC-32 of ARINC 665 (polynomial 0x04C11DB7, MSB first, register
/// 0xFFFFFFFF, result inverted), as MIAM CORE v1 sends it.
fn crc32_arinc665(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    !crc
}

/// CRC-16 (CCITT polynomial 0x1021, MSB first, register 0xFFFF), as MIAM
/// CORE v2 sends it.
fn crc16_arinc(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn core_pdu(text: &str) -> Option<CorePdu> {
    let b = text.as_bytes();
    if b.len() < 3 {
        return None;
    }
    let bpad = b[0];
    let hpad = b[1];
    if !matches!(bpad, b'0'..=b'3' | b'-' | b'.') || !matches!(hpad, b'0'..=b'3') {
        return None;
    }
    let rest = &text[2..];
    let (hdr_txt, body_txt) = rest.split_once('|')?;
    if hdr_txt.is_empty() {
        return None;
    }
    let mut hdr = base85_decode(hdr_txt)?;
    let hpad = (hpad - b'0') as usize;
    if hdr.len() < hpad + 1 {
        return None;
    }
    hdr.truncate(hdr.len() - hpad);

    // Padding sits at the end of a whole body: a frame cut inside its last
    // base85 group never got there, and one cut on a group boundary is
    // told by the v1 PDU length below.
    let mut body_pad = 0usize;
    let body: Vec<u8> = match bpad {
        b'0'..=b'3' => {
            let v = base85_decode(body_txt)?;
            let groups_full = body_txt
                .bytes()
                .filter(|c| *c != b'z' && !c.is_ascii_whitespace())
                .count()
                % 5
                == 0;
            if groups_full {
                body_pad = ((bpad - b'0') as usize).min(v.len());
            }
            v
        }
        b'-' => body_txt.as_bytes().to_vec(),
        _ => Vec::new(), // '.': no body
    };

    data_pdu(hdr, body, body_pad, false, body_txt)
}

/// Reads a CORE PDU from its decoded header and body (either transfer
/// encoding). `payload` is the body as received, kept for applications
/// whose body is not read.
fn data_pdu(
    hdr: Vec<u8>,
    mut body: Vec<u8>,
    body_pad: usize,
    v2_cut: bool,
    payload: &str,
) -> Option<CorePdu> {
    let version = hdr[0] & 0xF;
    let pdu_type_v = (hdr[0] >> 4) & 0xF;
    let pdu_type = match pdu_type_v {
        0 => "data",
        1 => "ack",
        2 => "aloha",
        3 => "aloha-reply",
        _ => "unknown",
    };
    let mut pdu = CorePdu {
        version,
        pdu_type,
        aircraft_id: None,
        app_id: None,
        msg_num: None,
        ack_result: None,
        acked_crc: None,
        tail: None,
        label: None,
        sublabel: None,
        crc: None,
        crc_ok: None,
        complete: true,
        compressed: false,
        text: None,
        data_len: 0,
        compression: 0,
        application: None,
    };
    // v1 Ack PDU: pdu_len (3), aircraft id (7), acknowledged msg_num (7
    // bits of octet 11), result (high nibble of octet 12: 0 ack, 1 nack,
    // 2 time expiry, 3 peer abort, 4 local abort; libacars
    // la_miam_core_v1_ack_parse), then the acknowledged message's CRC-32
    // (octets 16-19).
    if pdu_type_v == 1 && version == 1 && hdr.len() >= 20 {
        pdu.aircraft_id = Some(String::from_utf8_lossy(&hdr[4..11]).trim().to_owned());
        pdu.msg_num = Some((hdr[11] >> 1) & 0x7F);
        pdu.ack_result = Some((hdr[12] >> 4) & 0xF);
        pdu.acked_crc = Some(u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]));
        return Some(pdu);
    }
    if pdu_type_v != 0 || !(version == 1 || version == 2) {
        return Some(pdu); // non-DATA PDUs: type identification only
    }

    // DATA PDU header walk (v1 carries pdu_len + aircraft id; v2 goes
    // straight to the message fields, as libacars reads it).
    let mut h = &hdr[1..];
    if version == 1 {
        if h.len() < 19 {
            return Some(pdu);
        }
        // 24-bit pdu_len over header and body as received
        let pdu_len = ((h[0] as usize) << 16) | ((h[1] as usize) << 8) | h[2] as usize;
        pdu.complete = pdu_len <= hdr.len() + body.len() - body_pad;
        h = &h[3..];
        let id = String::from_utf8_lossy(&h[..7]).trim().to_owned();
        let tail = id.trim_start_matches('.').trim().to_owned();
        pdu.tail = (!tail.is_empty()).then_some(tail);
        pdu.aircraft_id = Some(id);
        h = &h[7..];
    } else if h.len() < 6 {
        return Some(pdu);
    } else {
        // v2 carries no PDU length; the transfer encoding says when the
        // body stops short of a whole one (base 41 only).
        pdu.complete = !v2_cut;
    }
    if pdu.complete {
        body.truncate(body.len() - body_pad);
    }
    pdu.msg_num = Some((h[0] >> 1) & 0x7F);
    h = &h[1..];
    let compression = ((h[0] << 2) | ((h[1] >> 6) & 0x3)) & 0x7;
    let app_type = h[1] & 0xF;
    h = &h[2..];
    let app_id_len = match app_type {
        0 => 2,
        1 => 4,
        2 | 3 => 6,
        t if version == 2 && (t & 0x8) != 0 && t != 0xD => (t & 0x7) as usize + 1,
        _ => 0,
    };
    let crc_len = if version == 1 { 4 } else { 2 };
    if app_id_len > 0 && h.len() >= app_id_len {
        let app_id = String::from_utf8_lossy(&h[..app_id_len]).trim().to_owned();
        if app_type <= 2 {
            // ACARS app ids: label, then sublabel and MFI when sent.
            pdu.label = app_id.get(..2).map(str::to_owned);
            pdu.sublabel = app_id.get(2..4).map(str::to_owned).filter(|v| !v.trim().is_empty());
        }
        pdu.app_id = Some(app_id);
        if h.len() >= app_id_len + crc_len {
            let c = &h[app_id_len..app_id_len + crc_len];
            pdu.crc = Some(c.iter().fold(0u32, |a, &b| (a << 8) | b as u32));
        }
    }
    let lzma = version == 2 && compression == 0x2;
    pdu.compression = compression;
    pdu.compressed = compression == 0x1 || lzma; // DEFLATE, v2 LZMA

    let mut unpack_failed = false;
    let data: Vec<u8> = if lzma && !body.is_empty() {
        match crate::lzma::decode_alone(&body, crate::lzma::MAX_OUTPUT) {
            Ok((v, whole)) => {
                pdu.complete &= whole;
                v
            }
            Err(_) => {
                unpack_failed = true;
                Vec::new()
            }
        }
    } else if compression == 0x1 && !body.is_empty() {
        // Raw deflate stream (libacars: inflateInit2 windowBits −15). A
        // stream cut short still gives the bytes before the cut.
        match inflate_raw(&body) {
            (v, true) => v,
            (v, false) if !pdu.complete && !v.is_empty() => v,
            _ => return None,
        }
    } else {
        body
    };
    if !data.is_empty() {
        let check = if version == 1 {
            crc32_arinc665(&data)
        } else {
            crc16_arinc(&data) as u32
        };
        pdu.crc_ok = Some(pdu.complete && pdu.crc == Some(check));
    } else if unpack_failed {
        pdu.crc_ok = Some(false);
    }
    pdu.data_len = data.len();
    if !data.is_empty() && data.iter().all(|&c| c == b'\r' || c == b'\n' || c == b'\t' || (0x20..0x7F).contains(&c)) {
        pdu.text = Some(String::from_utf8_lossy(&data).into_owned());
    }
    if app_type > 2 {
        if let Some(app_id) = pdu.app_id.clone() {
            pdu.application = Some(Box::new(crate::miam_apps::dispatch(
                &app_id,
                pdu.complete,
                pdu.crc_ok.unwrap_or(true),
                &data,
                payload,
            )));
        }
    }
    Some(pdu)
}

/// Base-41 single transfer (`TBB0...`, on H1): body padding (`A` none, `B`
/// one byte, `-` body sent as text, `.` no body), header padding (`A`/`B`),
/// 15 header characters, `/`, then the body. A trailing `#` stands for zero
/// words. Characters after the body's last whole word mean the copy stops
/// short. Only v2 DATA PDUs are sent this way.
fn base41_single_transfer(txt: &str) -> Option<CorePdu> {
    let b = txt.as_bytes();
    let bpad = b[0];
    let hpad = usize::from(b[1] == b'B');
    let delim = txt.find('/')?;
    let mut raw_hdr = txt.get(2..delim)?.to_owned();
    if raw_hdr.ends_with('#') {
        raw_hdr.pop();
        while raw_hdr.len() < 15 {
            raw_hdr.push('0');
        }
    }
    if raw_hdr.len() != 15 {
        return None;
    }
    let mut hdr = base41_decode(&raw_hdr)?;
    hdr.truncate(hdr.len() - hpad);
    let payload = &txt[delim + 1..];
    let (body, body_pad, cut) = match bpad {
        b'-' => (payload.as_bytes().to_vec(), 0, false),
        b'.' => (Vec::new(), 0, false),
        _ if payload.is_empty() => (Vec::new(), 0, false),
        _ => {
            let mut raw = payload.to_owned();
            if raw.ends_with('#') {
                raw.pop();
                raw.push_str("000");
            }
            let d = base41_decode(&raw)?;
            (d, usize::from(bpad == b'B'), !raw.len().is_multiple_of(3))
        }
    };
    if hdr[0] & 0xF != 2 || hdr[0] >> 4 != 0 {
        return None;
    }
    data_pdu(hdr, body, body_pad, cut, payload)
}

const BASE41_ALPHABET: &[u8; 41] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ:()*+";

/// Whole words of a base-41 run: every three characters are one big-endian
/// 16-bit word, c1 * 1681 + c2 * 41 + c3. Characters after the last whole
/// word are ignored. `None` when a character is outside the alphabet or a
/// word passes 16 bits.
pub(crate) fn base41_decode(s: &str) -> Option<Vec<u8>> {
    let idx = |c: u8| BASE41_ALPHABET.iter().position(|&a| a == c).map(|i| i as u32);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 3 * 2);
    for w in b.chunks_exact(3) {
        let v = idx(w[0])? * 1681 + idx(w[1])? * 41 + idx(w[2])?;
        if v > 0xFFFF {
            return None;
        }
        out.extend_from_slice(&(v as u16).to_be_bytes());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base85_encode(data: &[u8]) -> String {
        let mut s = String::new();
        for chunk in data.chunks(4) {
            let mut w = [0u8; 4];
            w[..chunk.len()].copy_from_slice(chunk);
            let mut v = u32::from_be_bytes(w) as u64;
            let mut digits = [0u8; 5];
            for d in digits.iter_mut().rev() {
                *d = (v % 85) as u8 + 0x21;
                v /= 85;
            }
            s.extend(digits.iter().map(|&d| d as char));
        }
        s
    }

    #[test]
    fn base85_roundtrip() {
        let data = b"MIAM-CORE-TEST!!";
        let enc = base85_encode(data);
        assert_eq!(base85_decode(&enc).unwrap(), data);
        // 'z' shorthand
        assert_eq!(base85_decode("z").unwrap(), vec![0, 0, 0, 0]);
    }

    #[test]
    fn file_transfer_frames_parse() {
        assert_eq!(
            parse("F012000345"),
            Some(MiamFrame::FileTransferReq { file_id: 12, file_size: 345 })
        );
        assert_eq!(
            parse("S012003abc"),
            Some(MiamFrame::FileSegment {
                file_id: 12,
                segment_id: 3,
                payload: "abc".into()
            })
        );
        assert_eq!(parse("not miam"), None);
    }

    #[test]
    fn v1_data_pdu_with_deflate_body_roundtrips() {
        // Build a v1 DATA PDU: header (ver 1, type 0), pdu_len, aircraft
        // id, msg_num/ack, compression=DEFLATE, app_type=2-char + CRC32.
        let inner = b"#T2BThis is the embedded MIAM payload";
        let compressed =
            miniz_oxide::deflate::compress_to_vec(inner, 6);
        let mut hdr = vec![0x01u8]; // version 1, pdu_type DATA
        let total = 20 + compressed.len();
        hdr.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
        hdr.extend_from_slice(b".N12345"); // aircraft id (7)
        hdr.push((42 << 1) | 1); // msg_num 42, ack
        // compression DEFLATE (0x1), encoding ISO5, app_type 0 (2-char):
        // comp = ((h0<<2)|(h1>>6))&7 → h0=0x00, h1=0b01_00_0000
        hdr.push(0x00);
        hdr.push(0x40);
        hdr.extend_from_slice(b"T2"); // app id
        hdr.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // CRC32 (not checked)
        // Pad both parts to whole base85 words; the pad counts ride in
        // the two characters after the frame id.
        let hpad = (4 - hdr.len() % 4) % 4;
        let bpad = (4 - compressed.len() % 4) % 4;
        let mut hdr_p = hdr.clone();
        hdr_p.extend(std::iter::repeat(0).take(hpad));
        let mut body_p = compressed.clone();
        body_p.extend(std::iter::repeat(0).take(bpad));
        let txt = format!("T{bpad}{hpad}{}|{}", base85_encode(&hdr_p), base85_encode(&body_p));

        let MiamFrame::SingleTransfer(pdu) = parse(&txt).expect("miam") else {
            panic!("expected single transfer");
        };
        assert_eq!(pdu.version, 1);
        assert_eq!(pdu.pdu_type, "data");
        assert_eq!(pdu.aircraft_id.as_deref(), Some(".N12345"));
        assert_eq!(pdu.msg_num, Some(42));
        assert!(pdu.compressed);
        assert_eq!(pdu.text.as_deref(), Some(std::str::from_utf8(inner).unwrap()));
    }

    #[test]
    fn v1_ack_pdu_names_aircraft_and_message() {
        // Real label MA ack (acars-decoder-typescript Label_MA.test.ts).
        let MiamFrame::SingleTransfer(pdu) = parse("T.0&HDeF/kSD`2HWSQz[N>qp|").expect("miam")
        else {
            panic!("expected single transfer");
        };
        assert_eq!(pdu.version, 1);
        assert_eq!(pdu.pdu_type, "ack");
        assert_eq!(pdu.aircraft_id.as_deref(), Some(".JA06XJ"));
        assert_eq!(pdu.msg_num, Some(86));
        assert_eq!(pdu.ack_result, Some(0));

        // A nack (octet 12 = 0x10), and the spare low bit of octet 11.
        let MiamFrame::SingleTransfer(pdu) = parse("T.0&HDeF/kSD`2HWSQ&-)\\1[N>qp|").unwrap() else {
            panic!("expected single transfer");
        };
        assert_eq!(pdu.ack_result, Some(1));
        let MiamFrame::SingleTransfer(pdu) = parse("T.0&HDeF/kSD`2HWSRz[N>qp|").unwrap() else {
            panic!("expected single transfer");
        };
        assert_eq!((pdu.msg_num, pdu.ack_result), (Some(86), Some(0)));
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    #[test]
    fn file_transfer_reassembles_to_core_pdu() {
        // Build a small v1 DATA core PDU text (uncompressed body).
        fn b85(data: &[u8]) -> String {
            let mut s = String::new();
            for chunk in data.chunks(4) {
                let mut w = [0u8; 4];
                w[..chunk.len()].copy_from_slice(chunk);
                let mut v = u32::from_be_bytes(w) as u64;
                let mut digits = [0u8; 5];
                for d in digits.iter_mut().rev() {
                    *d = (v % 85) as u8 + 0x21;
                    v /= 85;
                }
                s.extend(digits.iter().map(|&d| d as char));
            }
            s
        }
        let mut hdr = vec![0x01u8];
        hdr.extend_from_slice(&[0, 0, 32]);
        hdr.extend_from_slice(b".N00001");
        hdr.push(2 << 1);
        hdr.push(0x00); // no compression
        hdr.push(0x00); // ISO5, app type 0
        hdr.extend_from_slice(b"T2");
        hdr.extend_from_slice(&[0, 0, 0, 0]);
        let hpad = (4 - hdr.len() % 4) % 4;
        hdr.extend(std::iter::repeat(0).take(hpad));
        let core = format!("-{hpad}{}|HELLO FILE WORLD", b85(&hdr));

        let (a, b) = core.split_at(core.len() / 2);
        let mut fr = FileReassembler::new();
        let req = format!("F007{:06}", core.len());
        assert!(fr.push("N12345", &req, 0.0).is_none());
        assert!(fr.push("N12345", &format!("S007001{a}"), 1.0).is_none());
        let pdu = fr.push("N12345", &format!("S007002{b}"), 2.0).expect("complete");
        assert_eq!(pdu.version, 1);
        assert_eq!(pdu.text.as_deref(), Some("HELLO FILE WORLD"));
    }
}
