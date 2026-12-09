//! ATCS radio link frames (AAR S-5800, formerly ATCS Specification 200).
//!
//! On air (4800 bit/s NRZ 2-FSK, the lower tone is `1`):
//!
//! ```text
//! bit sync   40 bits 1010..., once per transmission
//! frame sync 40 bits 07 09 2A 44 6F, before every frame (frames run back
//!            to back, each with its own frame sync)
//! frame      N blocks of 85 bits
//! ```
//!
//! A block is one Reed-Solomon (16,12) codeword over GF(32) ([`crate::rs`],
//! 80 bits) with a busy bit after coded bits 15, 30, 45, 60 and 75. Base
//! stations clear the busy bits when their inbound channel is idle; mobile
//! and wayside transmitters always send 1.
//!
//! The 60 data bits of each block, in order, are the frame's octets least
//! significant bit first: data symbol 1 holds frame bits 0-4 (bit 0 in its
//! least significant bit), symbol 2 bits 5-9, and so on. The frame is
//!
//! ```text
//! octet 0   address type (Appendix U: 23 inbound to ground, 01 locomotives,
//!           05 RF wayside, FF broadcast, ...)
//! octet 1   pad count: zero bits added at the end
//! octet 2   length: number of 60-bit blocks
//! octet 3-4 header CRC over octets 0-2
//! ...       one datagram (may be empty), its CRC, then the zero pad
//! ```
//!
//! Both CRCs are the HDLC frame check (CRC-16/X-25), the low octet first.

use crate::rs;
use serde::Serialize;

/// Frame sync, first bit sent = bit 39.
pub const FRAME_SYNC: u64 = 0x07_092A_446F;
/// Frame sync length in bits.
pub const FRAME_SYNC_BITS: u32 = 40;
/// Frame sync bit errors a receiver accepts.
pub const MAX_SYNC_ERRORS: u32 = 5;
/// Coded block length on air (80 code bits + 5 busy bits).
pub const BLOCK_BITS: usize = 85;
/// Positions of the busy bits inside a block on air.
const BUSY_AT: [usize; 5] = [15, 31, 47, 63, 79];
/// Longest frame a receiver accepts, in blocks.
pub const MAX_BLOCKS: usize = 41;

/// One decoded ATCS radio frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RadioFrame {
    /// Destination address type (octet 0).
    pub address_type: u8,
    /// Zero bits padded at the end.
    pub pad_count: u8,
    /// Frame length in blocks.
    pub blocks: u8,
    /// The datagram (empty for an idle frame), even when its CRC failed.
    #[serde(with = "crate::hex_bytes")]
    pub datagram: Vec<u8>,
    /// Datagram CRC matched.
    pub packet_crc_ok: bool,
    /// Reed-Solomon symbols corrected over the frame.
    pub corrected_symbols: usize,
    /// Blocks the Reed-Solomon decoder could not correct.
    pub failed_blocks: usize,
    /// Busy bits of the frame in order (1 = the base's inbound channel
    /// is busy; always 1 from mobiles and waysides).
    pub busy_bits: Vec<u8>,
    /// Frame sync bit errors.
    pub sync_errors: u32,
    /// True when the stream had the other tone polarity.
    #[serde(skip)]
    pub inverted: bool,
}

impl RadioFrame {
    /// Idle frames (no datagram) that bases send to hold the channel.
    pub fn is_idle(&self) -> bool {
        self.datagram.is_empty()
    }

    /// True when most busy bits in the frame are set.
    pub fn busy(&self) -> bool {
        self.busy_bits.iter().filter(|&&b| b == 1).count() * 2 > self.busy_bits.len()
    }
}

/// CRC-16/X-25 (HDLC frame check sequence).
pub fn crc16_x25(bytes: &[u8]) -> u16 {
    let mut c: u16 = 0xFFFF;
    for &b in bytes {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x8408
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// Address type label (Appendix U).
pub fn address_type_label(t: u8) -> &'static str {
    match t {
        0x00 => "no call",
        0x01 => "locomotives",
        0x04 => "non-locomotive vehicles",
        0x05 => "RF wayside",
        0x06 => "trucks and portable terminals",
        0x23 => "inbound to ground",
        0x25 => "emergency broadcast",
        0x27 => "direct RF to RF",
        0xFF => "broadcast",
        _ => "other",
    }
}

/// Strip the busy bits from one on-air block and RS-decode it. Returns the
/// 60 data bits, the busy bits and the corrections (or `None` data).
fn decode_block(onair: &[u8]) -> (Option<([u8; 60], usize)>, [u8; 5]) {
    let mut busy = [0u8; 5];
    let mut code = [0u8; 80];
    let mut n = 0;
    let mut bi = 0;
    for (i, &b) in onair.iter().enumerate().take(BLOCK_BITS) {
        if BUSY_AT.contains(&i) {
            busy[bi] = b;
            bi += 1;
        } else {
            code[n] = b;
            n += 1;
        }
    }
    let mut sym = [0u8; 16];
    for (k, s) in sym.iter_mut().enumerate() {
        *s = (0..5).fold(0u8, |a, j| a | ((code[5 * k + j] & 1) << j));
    }
    let out = rs::decode(&sym).map(|(data, fixed)| {
        let mut bits = [0u8; 60];
        for (k, d) in data.iter().enumerate() {
            for j in 0..5 {
                bits[5 * k + j] = (d >> j) & 1;
            }
        }
        (bits, fixed)
    });
    (out, busy)
}

/// Encode frame bytes (header included, already padded to whole blocks)
/// into on-air block bits with the given busy bit value. For tests and the
/// synthetic modulator.
pub fn encode_blocks(frame: &[u8], busy: u8) -> Vec<u8> {
    let mut bits: Vec<u8> = frame
        .iter()
        .flat_map(|&b| (0..8).map(move |j| (b >> j) & 1))
        .collect();
    let blocks = frame.get(2).copied().unwrap_or(0) as usize;
    bits.resize(blocks * 60, 0);
    let mut out = Vec::new();
    for chunk in bits.chunks(60) {
        let mut data = [0u8; 12];
        for (k, d) in data.iter_mut().enumerate() {
            *d = (0..5).fold(0u8, |a, j| {
                a | (chunk.get(5 * k + j).copied().unwrap_or(0) << j)
            });
        }
        let code = rs::encode(&data);
        let mut n = 0;
        for i in 0..BLOCK_BITS {
            if BUSY_AT.contains(&i) {
                out.push(busy);
            } else {
                out.push((code[n / 5] >> (n % 5)) & 1);
                n += 1;
            }
        }
    }
    out
}

/// Build a radio frame's bytes (header, CRCs and zero pad) around a
/// datagram. For tests and the synthetic modulator.
pub fn build_frame(address_type: u8, datagram: &[u8]) -> Vec<u8> {
    let content_bits = (5 + datagram.len() + 2) * 8;
    let blocks = content_bits.div_ceil(60);
    let pad = blocks * 60 - content_bits;
    let mut f = vec![address_type, pad as u8, blocks as u8];
    let hc = crc16_x25(&f);
    f.extend_from_slice(&hc.to_le_bytes());
    f.extend_from_slice(datagram);
    f.extend_from_slice(&crc16_x25(datagram).to_le_bytes());
    f.resize((blocks * 60).div_ceil(8), 0);
    f
}

enum State {
    Hunt,
    Header {
        bits: Vec<u8>,
        errs: u32,
        inv: bool,
    },
    Body {
        bits: Vec<u8>,
        need: usize,
        header: ([u8; 60], usize, [u8; 5]),
        errs: u32,
        inv: bool,
    },
}

/// Streaming radio frame decoder over tone levels (1 = higher tone in the
/// receiver's polarity; both polarities are tried at the frame sync).
pub struct FrameDecoder {
    shift: u64,
    seen: u32,
    state: State,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            shift: 0,
            seen: 0,
            state: State::Hunt,
        }
    }

    /// True between a frame sync and the end of that frame.
    pub fn in_frame(&self) -> bool {
        !matches!(self.state, State::Hunt)
    }

    /// Feed one tone level; returns a frame when one completes.
    pub fn push(&mut self, level: u8) -> Option<RadioFrame> {
        let level = level & 1;
        match &mut self.state {
            State::Hunt => {
                self.shift = (self.shift << 1) | level as u64;
                self.seen = self.seen.saturating_add(1);
                if self.seen < FRAME_SYNC_BITS {
                    return None;
                }
                let mask = (1u64 << FRAME_SYNC_BITS) - 1;
                let w = self.shift & mask;
                // Spec polarity: the lower tone is 1, so a receiver whose
                // levels say 1 for the higher tone sees the sync inverted.
                for inv in [true, false] {
                    let v = if inv { !w & mask } else { w };
                    let errs = (v ^ FRAME_SYNC).count_ones();
                    if errs <= MAX_SYNC_ERRORS {
                        self.state = State::Header {
                            bits: Vec::with_capacity(BLOCK_BITS),
                            errs,
                            inv,
                        };
                        return None;
                    }
                }
                None
            }
            State::Header { bits, errs, inv } => {
                bits.push(level ^ (*inv as u8));
                if bits.len() < BLOCK_BITS {
                    return None;
                }
                let (errs, inv) = (*errs, *inv);
                let (dec, busy) = decode_block(bits);
                let Some((data, fixed)) = dec else {
                    self.reset();
                    return None;
                };
                let hdr: Vec<u8> = (0..5).map(|i| pack(&data[8 * i..8 * i + 8])).collect();
                let blocks = hdr[2] as usize;
                let crc = u16::from_le_bytes([hdr[3], hdr[4]]);
                if crc != crc16_x25(&hdr[..3]) || blocks == 0 || blocks > MAX_BLOCKS {
                    self.reset();
                    return None;
                }
                if blocks == 1 {
                    let f = finish(&[data], fixed, 0, busy.to_vec(), errs, inv);
                    self.reset();
                    return f;
                }
                self.state = State::Body {
                    bits: Vec::with_capacity((blocks - 1) * BLOCK_BITS),
                    need: (blocks - 1) * BLOCK_BITS,
                    header: (data, fixed, busy),
                    errs,
                    inv,
                };
                None
            }
            State::Body {
                bits,
                need,
                header,
                errs,
                inv,
            } => {
                bits.push(level ^ (*inv as u8));
                if bits.len() < *need {
                    return None;
                }
                let mut datas = vec![header.0];
                let mut fixed = header.1;
                let mut failed = 0;
                let mut busy = header.2.to_vec();
                for chunk in bits.chunks(BLOCK_BITS) {
                    let (dec, b) = decode_block(chunk);
                    busy.extend_from_slice(&b);
                    match dec {
                        Some((d, n)) => {
                            datas.push(d);
                            fixed += n;
                        }
                        None => {
                            datas.push([0; 60]);
                            failed += 1;
                        }
                    }
                }
                let f = finish(&datas, fixed, failed, busy, *errs, *inv);
                self.reset();
                f
            }
        }
    }

    fn reset(&mut self) {
        self.state = State::Hunt;
        self.shift = 0;
        self.seen = 0;
    }
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

fn pack(bits: &[u8]) -> u8 {
    bits.iter()
        .enumerate()
        .fold(0u8, |a, (j, &b)| a | ((b & 1) << j))
}

fn finish(
    datas: &[[u8; 60]],
    fixed: usize,
    failed: usize,
    busy: Vec<u8>,
    errs: u32,
    inv: bool,
) -> Option<RadioFrame> {
    let bits: Vec<u8> = datas.iter().flat_map(|d| d.iter().copied()).collect();
    let bytes: Vec<u8> = bits.chunks_exact(8).map(pack).collect();
    let (address_type, pad_count, blocks) = (bytes[0], bytes[1], bytes[2]);
    let content_bits = (blocks as usize * 60).checked_sub(pad_count as usize)?;
    let n = content_bits / 8;
    if n < 7 || n > bytes.len() {
        return None;
    }
    let datagram = bytes[5..n - 2].to_vec();
    let crc = u16::from_le_bytes([bytes[n - 2], bytes[n - 1]]);
    Some(RadioFrame {
        address_type,
        pad_count,
        blocks,
        packet_crc_ok: crc == crc16_x25(&datagram),
        datagram,
        corrected_symbols: fixed,
        failed_blocks: failed,
        busy_bits: busy,
        sync_errors: errs,
        inverted: inv,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn onair(frame: &[u8], busy: u8, flip: &[usize], higher_is_one: bool) -> Vec<u8> {
        let mut v: Vec<u8> = (0..40).map(|i| ((i & 1) ^ 1) as u8).collect();
        v.extend((0..40).rev().map(|i| ((FRAME_SYNC >> i) & 1) as u8));
        v.extend(encode_blocks(frame, busy));
        for &i in flip {
            v[i] ^= 1;
        }
        if higher_is_one {
            v.iter_mut().for_each(|b| *b ^= 1);
        }
        v
    }

    #[test]
    fn crc_catalogue_value() {
        assert_eq!(crc16_x25(b"123456789"), 0x906E);
    }

    #[test]
    fn decodes_frame_both_polarities_with_errors() {
        let dg = b"\x68\x00\x32\x00\xaa\x28\xa2\xa2\x5a\xa2\x18\xa2\x21\x17\xa1\x00hello world";
        let f = build_frame(0x23, dg);
        for pol in [false, true] {
            // sync errors + one bit error in each of two symbols of block 2
            let flips = [41, 45, 70, 80 + 85 + 3, 80 + 85 + 40];
            let mut d = FrameDecoder::new();
            let out: Vec<_> = onair(&f, 1, &flips, pol)
                .into_iter()
                .filter_map(|b| d.push(b))
                .collect();
            assert_eq!(out.len(), 1);
            let r = &out[0];
            assert_eq!(r.address_type, 0x23);
            assert!(r.packet_crc_ok);
            assert_eq!(r.datagram, dg.to_vec());
            assert_eq!(r.corrected_symbols, 2);
            assert_eq!(r.sync_errors, 3);
            assert!(r.busy());
        }
    }

    #[test]
    fn idle_frame_and_back_to_back_frames() {
        let idle = build_frame(0x00, &[]);
        assert_eq!(idle[2], 1);
        let mut bits = onair(&idle, 0, &[], false);
        bits.extend((0..40).rev().map(|i| ((FRAME_SYNC >> i) & 1) as u8));
        bits.extend(encode_blocks(
            &build_frame(0xFF, b"\x48\x00\x00\x00\x00\x00"),
            0,
        ));
        let mut d = FrameDecoder::new();
        let out: Vec<_> = bits.into_iter().filter_map(|b| d.push(b)).collect();
        assert_eq!(out.len(), 2);
        assert!(out[0].is_idle() && out[0].packet_crc_ok && !out[0].busy());
        assert_eq!(out[1].address_type, 0xFF);
    }

    #[test]
    fn bad_header_crc_is_rejected() {
        let mut f = build_frame(0x23, b"abc");
        f[3] ^= 1;
        let mut d = FrameDecoder::new();
        assert!(onair(&f, 1, &[], false)
            .into_iter()
            .all(|b| d.push(b).is_none()));
    }
}
