//! Bluetooth Classic (BR) baseband coding (Bluetooth Core Specification
//! Vol 2 Part B): access-code sync words, packet header, HEC, CRC, data
//! whitening, the two FEC schemes and the FHS payload.
//!
//! Bit sequences are `u8` 0/1 values in transmit order unless noted.
//!
//! What a passive receiver can learn, and how this module supports it:
//!
//! * Every packet starts with a 64-bit sync word derived from the lower
//!   address part (LAP) of the piconet master (or of the paged device, or
//!   the reserved inquiry LAPs). The sync word is a (64,30) code word, so a
//!   receiver that has never seen the device can test any 64 received bits:
//!   take the LAP they contain, regenerate the sync word and compare
//!   ([`SyncTable`]).
//! * The header check (HEC) and payload CRC are seeded with the upper
//!   address part (UAP), and header and payload are whitened with six bits
//!   of the master clock. Neither is sent in the clear, but there are only
//!   64 whitening seeds: for each one the header yields exactly one UAP
//!   that satisfies the HEC, and a payload CRC that also verifies under
//!   that UAP confirms both ([`decode_packet`]).
//! * Inquiry responses use the general inquiry access code and a fixed
//!   UAP of zero, so their FHS payload (the responder's full address, class
//!   of device and clock) and any extended inquiry response decode
//!   outright.

pub mod demod;

use crate::ble::ll::Whitener;
use serde_json::{json, Value};

/// General inquiry access code LAP.
pub const GIAC_LAP: u32 = 0x9E_8B33;
/// Limited (dedicated) inquiry access code LAP.
pub const LIAC_LAP: u32 = 0x9E_8B00;
/// Default check initialization: the UAP used for HEC and CRC in inquiry
/// responses.
pub const DCI: u8 = 0x00;

/// Generator of the (64,30) expurgated BCH code, octal 260534236651.
const BCH_GEN: u64 = 0o260534236651;
/// The 64-bit PN sequence XORed over the code word; bit `i` is `p_i`.
const PN: u64 = 0x8384_8D96_BBCC_54FC;

/// True for the 64 LAPs reserved for inquiry (0x9E8B00–0x9E8B3F).
pub fn is_inquiry_lap(lap: u32) -> bool {
    (0x9E_8B00..=0x9E_8B3F).contains(&lap)
}

/// Remainder of `a` modulo the BCH generator (GF(2) polynomials, bit `i` is
/// the coefficient of `D^i`).
fn bch_mod(mut a: u64) -> u64 {
    for i in (34..64).rev() {
        if a & (1 << i) != 0 {
            a ^= BCH_GEN << (i - 34);
        }
    }
    a
}

/// The 64-bit sync word for a LAP (§6.3.3.1). Bit `i` of the result is the
/// `i`-th transmitted bit: parity in bits 0–33, the LAP in bits 34–57 and
/// the six-bit Barker extension in bits 58–63.
pub fn sync_word(lap: u32) -> u64 {
    let lap = (lap & 0xFF_FFFF) as u64;
    // Appended bits a24..a29: 001101 when a23 = 0, else 110010.
    let ext: u64 = if lap & 0x80_0000 == 0 { 0b101100 } else { 0b010011 };
    let info = lap | (ext << 24);
    let scrambled = info ^ (PN >> 34);
    let parity = bch_mod(scrambled << 34);
    ((scrambled << 34) | parity) ^ PN
}

/// The sync word written the way the specification's sample data prints
/// it: first transmitted bit as the most significant.
pub fn sync_word_transmit_order_hex(lap: u32) -> String {
    format!("{:016x}", sync_word(lap).reverse_bits())
}

/// Byte-indexed tables that regenerate the sync word of any LAP with three
/// lookups (the code is linear, so the word for a LAP is the XOR of the
/// words contributed by each of its bytes and a constant).
pub struct SyncTable {
    t: [[u64; 256]; 3],
    /// Constant term for a23 = 0 and a23 = 1.
    base: [u64; 2],
}

impl Default for SyncTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncTable {
    pub fn new() -> Self {
        // Linear part: parity + info contribution of each LAP bit.
        let lin = |info: u64| -> u64 { (info << 34) | bch_mod(info << 34) };
        let mut t = [[0u64; 256]; 3];
        for (byte, table) in t.iter_mut().enumerate() {
            for (v, slot) in table.iter_mut().enumerate() {
                *slot = lin((v as u64) << (8 * byte));
            }
        }
        // Constant part: the PN scrambling and the Barker extension.
        let konst = |ext: u64| -> u64 {
            let x = (ext << 24) ^ (PN >> 34);
            lin(x) ^ PN
        };
        Self { t, base: [konst(0b101100), konst(0b010011)] }
    }

    #[inline]
    pub fn sync_word(&self, lap: u32) -> u64 {
        self.t[0][(lap & 0xFF) as usize]
            ^ self.t[1][((lap >> 8) & 0xFF) as usize]
            ^ self.t[2][((lap >> 16) & 0xFF) as usize]
            ^ self.base[((lap >> 23) & 1) as usize]
    }

    /// Test 64 received bits (bit `i` = `i`-th received): returns the LAP
    /// they carry and how many of the other 40 bits disagree with that
    /// LAP's sync word.
    #[inline]
    pub fn check(&self, received: u64) -> (u32, u32) {
        let lap = ((received >> 34) & 0xFF_FFFF) as u32;
        (lap, (received ^ self.sync_word(lap)).count_ones())
    }
}

/// The 72-bit access code for a LAP: 4-bit preamble, sync word, 4-bit
/// trailer (§6.3). An ID packet is the first 68 bits.
pub fn access_code(lap: u32) -> Vec<u8> {
    let sw = sync_word(lap);
    let first = (sw & 1) as u8;
    let last = ((sw >> 63) & 1) as u8;
    // Preamble and trailer extend the alternation away from the sync word.
    let mut bits = vec![first, first ^ 1, first, first ^ 1];
    bits.extend((0..64).map(|i| ((sw >> i) & 1) as u8));
    bits.extend([last ^ 1, last, last ^ 1, last]);
    bits
}

/// Data whitener for a packet sent while the six clock bits CLK1–CLK6 are
/// `clk6` (bit 0 = CLK1). Register positions 0–5 take the clock bits and
/// position 6 is one (§7.2).
pub fn whitener(clk6: u8) -> Whitener {
    let mut pos = [0u8; 7];
    for (i, p) in pos.iter_mut().enumerate().take(6) {
        *p = (clk6 >> i) & 1;
    }
    pos[6] = 1;
    Whitener::from_positions(pos)
}

/// Header error check over the ten header bits, seeded with the UAP
/// (§7.1.1): generator `D^8 + D^7 + D^5 + D^2 + D + 1`. Returns the eight
/// HEC bits in transmit order.
pub fn hec(header10: &[u8], uap: u8) -> [u8; 8] {
    let mut reg = uap;
    for &d in header10 {
        let fb = (reg >> 7) ^ (d & 1);
        reg <<= 1;
        if fb != 0 {
            reg ^= 0xA7;
        }
    }
    let mut out = [0u8; 8];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (reg >> (7 - i)) & 1;
    }
    out
}

/// Payload CRC (§7.1.2): generator `D^16 + D^12 + D^5 + 1`, seeded with the
/// UAP. Returns the sixteen CRC bits in transmit order.
pub fn crc16(bits: &[u8], uap: u8) -> [u8; 16] {
    let mut reg: u16 = uap as u16;
    for &d in bits {
        let fb = (reg >> 15) ^ (d as u16 & 1);
        reg <<= 1;
        if fb != 0 {
            reg ^= 0x1021;
        }
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = ((reg >> (15 - i)) & 1) as u8;
    }
    out
}

/// Rate 1/3 FEC: every bit sent three times.
pub fn fec13_encode(bits: &[u8]) -> Vec<u8> {
    bits.iter().flat_map(|&b| [b, b, b]).collect()
}

/// Majority-decode rate 1/3 FEC; also returns how many triples were not
/// unanimous.
pub fn fec13_decode(bits: &[u8]) -> (Vec<u8>, u32) {
    let mut fixed = 0;
    let out = bits
        .chunks_exact(3)
        .map(|c| {
            let s = c[0] + c[1] + c[2];
            if s == 1 || s == 2 {
                fixed += 1;
            }
            (s >= 2) as u8
        })
        .collect();
    (out, fixed)
}

/// Parity of one (15,10) shortened Hamming block, generator
/// `D^5 + D^4 + D^2 + 1` (§7.5), as five bits in transmit order.
fn fec23_parity(info10: &[u8]) -> [u8; 5] {
    let mut reg = 0u8;
    for &d in info10 {
        let fb = ((reg >> 4) & 1) ^ (d & 1);
        reg = (reg << 1) & 0x1F;
        if fb != 0 {
            reg ^= 0x15;
        }
    }
    let mut out = [0u8; 5];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (reg >> (4 - i)) & 1;
    }
    out
}

/// Rate 2/3 FEC encode; the input is zero-padded to a multiple of ten bits.
pub fn fec23_encode(bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bits.len().div_ceil(10) * 15);
    for chunk in bits.chunks(10) {
        let mut block = [0u8; 10];
        block[..chunk.len()].copy_from_slice(chunk);
        out.extend(block);
        out.extend(fec23_parity(&block));
    }
    out
}

/// Rate 2/3 FEC decode of whole 15-bit blocks, correcting one error per
/// block. Returns the information bits, the number of corrected blocks and
/// the number of blocks with an uncorrectable (multi-bit) error pattern.
pub fn fec23_decode(bits: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut out = Vec::with_capacity(bits.len() / 15 * 10);
    let (mut fixed, mut bad) = (0, 0);
    for block in bits.chunks_exact(15) {
        let mut b = [0u8; 15];
        b.copy_from_slice(block);
        let p = fec23_parity(&b[..10]);
        if p != b[10..] {
            // Find the single flip that makes the block a code word.
            let mut repaired = false;
            for i in 0..15 {
                b[i] ^= 1;
                if fec23_parity(&b[..10]) == b[10..] {
                    repaired = true;
                    break;
                }
                b[i] ^= 1;
            }
            if repaired { fixed += 1 } else { bad += 1 }
        }
        out.extend(&b[..10]);
    }
    (out, fixed, bad)
}

/// Baseband packet type names for the 4-bit TYPE code on a BR ACL or SCO
/// logical transport. On EDR and eSCO transports some codes mean other
/// packets (4 = 2-DH1, 8 = 3-DH1, 10/11 = 2-DH3/3-DH3, 14/15 =
/// 2-DH5/3-DH5, 7 = EV3, 12/13 = EV4/EV5); the header alone cannot tell.
pub fn packet_type_name(t: u8) -> &'static str {
    match t & 0x0F {
        0 => "NULL",
        1 => "POLL",
        2 => "FHS",
        3 => "DM1",
        4 => "DH1",
        5 => "HV1",
        6 => "HV2",
        7 => "HV3",
        8 => "DV",
        9 => "AUX1",
        10 => "DM3",
        11 => "DH3",
        12 => "EV4",
        13 => "EV5",
        14 => "DM5",
        _ => "DH5",
    }
}

/// The ten header bits before the HEC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub lt_addr: u8,
    pub packet_type: u8,
    pub flow: bool,
    pub arqn: bool,
    pub seqn: bool,
}

impl Header {
    pub fn to_bits(&self) -> [u8; 10] {
        let mut b = [0u8; 10];
        for i in 0..3 {
            b[i] = (self.lt_addr >> i) & 1;
        }
        for i in 0..4 {
            b[3 + i] = (self.packet_type >> i) & 1;
        }
        b[7] = self.flow as u8;
        b[8] = self.arqn as u8;
        b[9] = self.seqn as u8;
        b
    }

    pub fn from_bits(b: &[u8]) -> Self {
        Self {
            lt_addr: b[0] | (b[1] << 1) | (b[2] << 2),
            packet_type: b[3] | (b[4] << 1) | (b[5] << 2) | (b[6] << 3),
            flow: b[7] != 0,
            arqn: b[8] != 0,
            seqn: b[9] != 0,
        }
    }
}

fn bits_from(value: u64, n: usize) -> impl Iterator<Item = u8> {
    (0..n).map(move |i| ((value >> i) & 1) as u8)
}

fn bits_to(bits: &[u8]) -> u64 {
    bits.iter().enumerate().fold(0u64, |acc, (i, &b)| acc | ((b as u64) << i))
}

/// Pack bits (LSB first) into bytes, dropping a trailing partial byte.
fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks_exact(8).map(|c| bits_to(c) as u8).collect()
}

/// FHS payload (§6.5.1.4): the sender's address, class and clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fhs {
    pub lap: u32,
    pub uap: u8,
    pub nap: u16,
    /// An extended inquiry response packet follows.
    pub eir: bool,
    pub sr: u8,
    pub class_of_device: u32,
    pub lt_addr: u8,
    /// CLK27–2 of the sender.
    pub clk27_2: u32,
    pub page_scan_mode: u8,
}

impl Fhs {
    /// The 144 information bits.
    pub fn to_bits(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(144);
        b.extend(bits_from(sync_word(self.lap) & 0x3_FFFF_FFFF, 34));
        b.extend(bits_from(self.lap as u64, 24));
        b.push(self.eir as u8);
        b.push(0);
        b.extend(bits_from(self.sr as u64, 2));
        b.extend(bits_from(0, 2));
        b.extend(bits_from(self.uap as u64, 8));
        b.extend(bits_from(self.nap as u64, 16));
        b.extend(bits_from(self.class_of_device as u64, 24));
        b.extend(bits_from(self.lt_addr as u64, 3));
        b.extend(bits_from(self.clk27_2 as u64, 26));
        b.extend(bits_from(self.page_scan_mode as u64, 3));
        b
    }

    pub fn from_bits(b: &[u8]) -> Option<Self> {
        if b.len() < 144 {
            return None;
        }
        Some(Self {
            lap: bits_to(&b[34..58]) as u32,
            eir: b[58] != 0,
            sr: bits_to(&b[60..62]) as u8,
            uap: bits_to(&b[64..72]) as u8,
            nap: bits_to(&b[72..88]) as u16,
            class_of_device: bits_to(&b[88..112]) as u32,
            lt_addr: bits_to(&b[112..115]) as u8,
            clk27_2: bits_to(&b[115..141]) as u32,
            page_scan_mode: bits_to(&b[141..144]) as u8,
        })
    }

    /// True when the parity bits carried in the payload are the ones the
    /// LAP's sync word has (a strong consistency check beyond the CRC).
    pub fn parity_consistent(b: &[u8]) -> bool {
        b.len() >= 58 && bits_to(&b[..34]) == sync_word(bits_to(&b[34..58]) as u32) & 0x3_FFFF_FFFF
    }

    /// `NAP:UAP:LAP` as a device address string.
    pub fn bd_addr(&self) -> String {
        format_bd_addr(self.nap, self.uap, self.lap)
    }
}

/// Format a full device address `AA:BB:CC:DD:EE:FF`.
pub fn format_bd_addr(nap: u16, uap: u8, lap: u32) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        nap >> 8,
        nap & 0xFF,
        uap,
        (lap >> 16) & 0xFF,
        (lap >> 8) & 0xFF,
        lap & 0xFF
    )
}

/// Decode a class-of-device value (Assigned Numbers §2.8).
pub fn class_of_device_json(cod: u32) -> Value {
    let major = match (cod >> 8) & 0x1F {
        0 => "miscellaneous",
        1 => "computer",
        2 => "phone",
        3 => "network access point",
        4 => "audio/video",
        5 => "peripheral",
        6 => "imaging",
        7 => "wearable",
        8 => "toy",
        9 => "health",
        31 => "uncategorized",
        _ => "reserved",
    };
    let mut services = Vec::new();
    for (bit, name) in [
        (13, "limited discoverable"),
        (14, "le audio"),
        (16, "positioning"),
        (17, "networking"),
        (18, "rendering"),
        (19, "capturing"),
        (20, "object transfer"),
        (21, "audio"),
        (22, "telephony"),
        (23, "information"),
    ] {
        if cod & (1 << bit) != 0 {
            services.push(name);
        }
    }
    json!({
        "value": format!("{cod:06x}"),
        "major": major,
        "minor": (cod >> 2) & 0x3F,
        "services": services,
    })
}

/// What the payload of a packet turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// No payload (ID, NULL, POLL) or one this receiver does not decode.
    None,
    /// FHS with a verified CRC.
    Fhs(Fhs),
    /// ACL data with a verified CRC: logical link ID and the user bytes.
    Acl { llid: u8, data: Vec<u8> },
}

/// A packet header (and payload) decoded under one whitening seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// Whitening seed: clock bits CLK1–CLK6 at transmission.
    pub clk6: u8,
    /// UAP that satisfies the HEC under this seed.
    pub uap: u8,
    pub header: Header,
    pub payload: Payload,
    /// The payload CRC verified, which confirms `clk6` and `uap`.
    pub crc_ok: bool,
    /// Header triples that needed a majority vote.
    pub header_fec_fixed: u32,
}

/// Longest user payload per ACL packet type: (bytes, FEC 2/3, 16-bit
/// payload header).
fn acl_shape(packet_type: u8) -> Option<(usize, bool, bool)> {
    Some(match packet_type {
        3 => (17, true, false),
        4 => (27, false, false),
        10 => (121, true, true),
        11 => (183, false, true),
        14 => (224, true, true),
        15 => (339, false, true),
        _ => return None,
    })
}

/// Try to decode the payload that follows a header, given the whitener
/// state after the header. `raw` holds the received bits after the header.
fn decode_payload(header: &Header, uap: u8, mut w: Whitener, raw: &[u8]) -> Payload {
    let mut unwhiten = |bits: &mut [u8]| {
        for b in bits.iter_mut() {
            *b ^= w.next_bit();
        }
    };
    if header.packet_type == 2 {
        if raw.len() < 240 {
            return Payload::None;
        }
        let (mut info, _, bad) = fec23_decode(&raw[..240]);
        if bad > 0 {
            return Payload::None;
        }
        unwhiten(&mut info);
        if crc16(&info[..144], uap)[..] != info[144..160] || !Fhs::parity_consistent(&info) {
            return Payload::None;
        }
        return Fhs::from_bits(&info).map_or(Payload::None, Payload::Fhs);
    }
    let Some((max_len, fec, wide)) = acl_shape(header.packet_type) else {
        return Payload::None;
    };
    let hdr_bits = if wide { 16 } else { 8 };
    // Payload header + longest body + CRC, before FEC.
    let max_info = hdr_bits + max_len * 8 + 16;
    let mut info = if fec {
        let blocks = (raw.len() / 15).min(max_info.div_ceil(10));
        fec23_decode(&raw[..blocks * 15]).0
    } else {
        raw[..raw.len().min(max_info)].to_vec()
    };
    if info.len() < hdr_bits + 16 {
        return Payload::None;
    }
    unwhiten(&mut info);
    let llid = info[0] | (info[1] << 1);
    let len = if wide { bits_to(&info[3..13]) as usize } else { bits_to(&info[3..8]) as usize };
    // LLID 0 is undefined; a zero-length body proves too little.
    if llid == 0 || len == 0 || len > max_len {
        return Payload::None;
    }
    let body_end = hdr_bits + len * 8;
    if info.len() < body_end + 16 || crc16(&info[..body_end], uap)[..] != info[body_end..body_end + 16] {
        return Payload::None;
    }
    Payload::Acl { llid, data: bits_to_bytes(&info[hdr_bits..body_end]) }
}

/// The UAP for which `hec` is the header check of `header10`, by inverting
/// the HEC register.
fn uap_for_hec(header10: &[u8], hec_bits: &[u8]) -> u8 {
    // Register after the ten data bits, as transmitted (position 7 first).
    let mut reg = 0u8;
    for (i, &b) in hec_bits.iter().enumerate() {
        reg |= b << (7 - i);
    }
    // Run the LFSR backwards over the data bits.
    for &d in header10.iter().rev() {
        // Forward: fb = msb ^ d; reg = (reg << 1) ^ (fb ? 0xA7 : 0).
        // Bit 0 of the new register equals fb (0xA7 has bit 0 set).
        let fb = reg & 1;
        if fb != 0 {
            reg ^= 0xA7;
        }
        reg = (reg >> 1) | ((fb ^ (d & 1)) << 7);
    }
    reg
}

/// Decode the 54 header bits and whatever payload follows, for every
/// whitening seed (`known_uap = None`) or only the seeds consistent with a
/// known UAP. `after_ac` are the received bits right after the 72-bit
/// access code.
///
/// With no known UAP every seed yields a candidate, so only entries with
/// `crc_ok` are evidence; they are listed first.
pub fn decode_packet(after_ac: &[u8], known_uap: Option<u8>) -> Vec<Decoded> {
    if after_ac.len() < 54 {
        return Vec::new();
    }
    let (hdr, fixed) = fec13_decode(&after_ac[..54]);
    let mut out = Vec::new();
    for clk6 in 0..64u8 {
        let mut w = whitener(clk6);
        let plain: Vec<u8> = hdr.iter().map(|&b| b ^ w.next_bit()).collect();
        let uap = uap_for_hec(&plain[..10], &plain[10..18]);
        if known_uap.is_some_and(|k| k != uap) {
            continue;
        }
        let header = Header::from_bits(&plain);
        let payload = decode_payload(&header, uap, w, &after_ac[54..]);
        let crc_ok = payload != Payload::None;
        out.push(Decoded { clk6, uap, header, payload, crc_ok, header_fec_fixed: fixed });
    }
    out.sort_by_key(|d| !d.crc_ok);
    out
}

/// Build the on-air bits of a packet (access code, header, payload). Used
/// by the loopback tests, the corpus generator and the libbtbb oracle
/// check in `bench/bluetooth`.
pub fn encode_packet(lap: u32, uap: u8, clk6: u8, header: Header, payload: &Payload) -> Vec<u8> {
    let mut bits = access_code(lap);
    let mut w = whitener(clk6);
    let mut whiten = |bits: &mut [u8]| {
        for b in bits.iter_mut() {
            *b ^= w.next_bit();
        }
    };
    let mut h = header.to_bits().to_vec();
    h.extend(hec(&header.to_bits(), uap));
    whiten(&mut h);
    bits.extend(fec13_encode(&h));
    match payload {
        Payload::None => {}
        Payload::Fhs(f) => {
            let mut info = f.to_bits();
            let crc = crc16(&info, uap);
            info.extend(crc);
            whiten(&mut info);
            bits.extend(fec23_encode(&info));
        }
        Payload::Acl { llid, data } => {
            let (_, fec, wide) = acl_shape(header.packet_type).expect("ACL data packet type");
            let mut info: Vec<u8> = bits_from(*llid as u64, 2).collect();
            info.push(1); // FLOW
            if wide {
                info.extend(bits_from(data.len() as u64, 10));
                info.extend([0, 0, 0]);
            } else {
                info.extend(bits_from(data.len() as u64, 5));
            }
            for &byte in data {
                info.extend(bits_from(byte as u64, 8));
            }
            let crc = crc16(&info, uap);
            info.extend(crc);
            whiten(&mut info);
            bits.extend(if fec { fec23_encode(&info) } else { info });
        }
    }
    bits
}

/// The 68-bit ID packet for a LAP (access code without the trailer).
pub fn id_packet(lap: u32) -> Vec<u8> {
    let mut b = access_code(lap);
    b.truncate(68);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sync words from the specification's sample data (Vol 2 Part G),
    /// printed first-transmitted-bit first.
    #[test]
    fn sync_words_match_published_samples() {
        assert_eq!(sync_word_transmit_order_hex(0x000000), "7e7041e34000000d");
        assert_eq!(sync_word_transmit_order_hex(0xFFFFFF), "e758b5227ffffff2");
        assert_eq!(sync_word_transmit_order_hex(GIAC_LAP), "475c58cc73345e72");
    }

    #[test]
    fn table_matches_direct_generation_and_detects_errors() {
        let t = SyncTable::new();
        let mut x = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let lap = (x & 0xFF_FFFF) as u32;
            let sw = sync_word(lap);
            assert_eq!(t.sync_word(lap), sw);
            assert_eq!(t.check(sw), (lap, 0));
            assert_eq!(t.check(sw ^ 0b101), (lap, 2));
            assert_eq!(((sw >> 34) & 0xFF_FFFF) as u32, lap);
        }
        // The code's minimum distance is 14: two different LAPs differ in
        // many check bits, so random data rarely passes.
        let (_, d) = t.check(sync_word(0x123456) ^ (1 << 40));
        assert!(d >= 10, "a corrupted LAP bit leaves {d} check-bit errors");
    }

    #[test]
    fn access_code_shape() {
        let ac = access_code(GIAC_LAP);
        assert_eq!(ac.len(), 72);
        // Preamble alternates into the first sync bit, trailer out of the last.
        assert_ne!(ac[3], ac[4]);
        assert_ne!(ac[2], ac[3]);
        assert_ne!(ac[67], ac[68]);
        assert_ne!(ac[68], ac[69]);
        assert_eq!(id_packet(GIAC_LAP).len(), 68);
        assert!(is_inquiry_lap(GIAC_LAP) && is_inquiry_lap(LIAC_LAP) && !is_inquiry_lap(0x123456));
    }

    #[test]
    fn fec_roundtrips_and_corrects() {
        let info: Vec<u8> = (0..40).map(|i| ((i * 7 + 3) % 5 == 0) as u8).collect();
        let mut coded = fec23_encode(&info);
        assert_eq!(coded.len(), 60);
        assert_eq!(fec23_decode(&coded), (info.clone(), 0, 0));
        coded[3] ^= 1; // info bit of block 0
        coded[15 + 12] ^= 1; // parity bit of block 1
        assert_eq!(fec23_decode(&coded), (info.clone(), 2, 0));
        let h: Vec<u8> = vec![1, 0, 1, 1, 0, 0];
        let mut t = fec13_encode(&h);
        t[4] ^= 1;
        assert_eq!(fec13_decode(&t), (h, 1));
    }

    #[test]
    fn hec_inversion_recovers_the_uap() {
        let h = Header { lt_addr: 5, packet_type: 4, flow: true, arqn: false, seqn: true }.to_bits();
        for uap in [0x00u8, 0x47, 0xA5, 0xFF] {
            assert_eq!(uap_for_hec(&h, &hec(&h, uap)), uap);
        }
    }

    #[test]
    fn packet_roundtrip_recovers_uap_and_clock() {
        let header = Header { lt_addr: 1, packet_type: 3, flow: true, arqn: true, seqn: false };
        let payload = Payload::Acl { llid: 2, data: b"hello xng".to_vec() };
        let bits = encode_packet(0x5F2A1C, 0x4E, 0x2B, header, &payload);
        let found = decode_packet(&bits[72..], None);
        assert_eq!(found.len(), 64);
        let good: Vec<_> = found.iter().filter(|d| d.crc_ok).collect();
        assert_eq!(good.len(), 1);
        assert_eq!((good[0].uap, good[0].clk6), (0x4E, 0x2B));
        assert_eq!(good[0].header, header);
        assert_eq!(good[0].payload, payload);
        // With the UAP known only matching seeds remain.
        assert!(decode_packet(&bits[72..], Some(0x4E)).iter().all(|d| d.uap == 0x4E));

        for (t, n) in [(4u8, 27usize), (10, 121), (11, 183), (14, 224), (15, 339)] {
            let header = Header { lt_addr: 3, packet_type: t, flow: false, arqn: false, seqn: true };
            let data: Vec<u8> = (0..n).map(|i| (i * 31 + t as usize) as u8).collect();
            let payload = Payload::Acl { llid: 1, data };
            let bits = encode_packet(0x00ABCD, 0x99, 0x15, header, &payload);
            let best = &decode_packet(&bits[72..], None)[0];
            assert!(best.crc_ok, "{}", packet_type_name(t));
            assert_eq!((best.uap, best.clk6), (0x99, 0x15));
            assert_eq!(best.payload, payload);
        }
    }

    #[test]
    fn inquiry_response_fhs_decodes_with_dci() {
        let fhs = Fhs {
            lap: 0x60_1F2A,
            uap: 0x60,
            nap: 0x0C9A,
            eir: true,
            sr: 1,
            class_of_device: 0x5A_020C,
            lt_addr: 0,
            clk27_2: 0x123_4567,
            page_scan_mode: 0,
        };
        let header = Header { lt_addr: 0, packet_type: 2, flow: false, arqn: false, seqn: false };
        let mut bits = encode_packet(GIAC_LAP, DCI, 0x11, header, &Payload::Fhs(fhs.clone()));
        // One channel error in the FEC-protected payload.
        bits[72 + 54 + 100] ^= 1;
        let found = decode_packet(&bits[72..], Some(DCI));
        let best = &found[0];
        assert!(best.crc_ok);
        assert_eq!(best.payload, Payload::Fhs(fhs.clone()));
        assert_eq!(fhs.bd_addr(), "0C:9A:60:60:1F:2A");
        let cod = class_of_device_json(fhs.class_of_device);
        assert_eq!(cod["major"], "phone");
        assert_eq!(cod["services"][0], "networking");
    }
}
