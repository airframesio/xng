//! The WSPR signal and message format.
//!
//! A transmission is 162 symbols of continuous-phase 4-FSK, 12000/8192 baud
//! (0.683 s each, 110.6 s in all) with tones the same 1.4648 Hz apart,
//! starting one second into an even UTC minute. Each symbol carries one
//! bit of a fixed synchronising pattern (the low bit) and one bit of data
//! (the high bit). The data bits are 50 message bits and 31 zero tail bits
//! through a rate 1/2, constraint length 32 convolutional code, interleaved
//! by bit-reversed index.

use num_complex::Complex;
use std::collections::HashMap;

/// Channel symbols in a transmission.
pub const NSYM: usize = 162;
/// Message bits.
pub const NBITS: usize = 50;
/// Message bits plus the encoder tail.
pub const NTAIL: usize = 81;
/// Audio samples per symbol at 12 kHz.
pub const NSPS: usize = 8192;
/// Symbol rate and tone spacing, Hz.
pub const BAUD: f64 = 12_000.0 / NSPS as f64;
/// Start of the first symbol after the two-minute boundary, seconds.
pub const NOMINAL_START_S: f64 = 1.0;
/// Period length, seconds.
pub const PERIOD_S: f64 = 120.0;

pub const POLY1: u32 = 0xF2D0_5351;
pub const POLY2: u32 = 0xE461_3C47;

/// The synchronising bit of each symbol.
pub const SYNC: [u8; NSYM] = sync_bits(
    b"110000001000111000100101111000000010010100000010110011010001101000011010101010010010110001101010001000001001001110110011010001110000010100110000000110101100011000",
);

const fn sync_bits(s: &[u8; NSYM]) -> [u8; NSYM] {
    let mut out = [0u8; NSYM];
    let mut i = 0;
    while i < NSYM {
        out[i] = s[i] - b'0';
        i += 1;
    }
    out
}

/// Where each encoder output bit goes: `ORDER[p]` is the symbol that
/// carries coded bit `p`.
pub fn interleave_order() -> [usize; NSYM] {
    let mut order = [0usize; NSYM];
    let mut p = 0;
    for i in 0u32..256 {
        let j = (i as u8).reverse_bits() as usize;
        if j < NSYM {
            order[p] = j;
            p += 1;
        }
    }
    order
}

/// The two coded bits the encoder emits when its register is `reg` (newest
/// bit lowest).
#[inline]
pub fn branch(reg: u32) -> (u8, u8) {
    (
        ((reg & POLY1).count_ones() & 1) as u8,
        ((reg & POLY2).count_ones() & 1) as u8,
    )
}

/// Encode 50 message bits (bit 49 first) into the 162 data bits, in
/// transmission (interleaved) order.
pub fn encode(msg: u64) -> [u8; NSYM] {
    let order = interleave_order();
    let mut out = [0u8; NSYM];
    let mut reg = 0u32;
    for i in 0..NTAIL {
        let bit = if i < NBITS {
            (msg >> (NBITS - 1 - i)) & 1
        } else {
            0
        } as u32;
        reg = (reg << 1) | bit;
        let (a, b) = branch(reg);
        out[order[2 * i]] = a;
        out[order[2 * i + 1]] = b;
    }
    out
}

/// The four-level channel symbols of a message.
pub fn symbols(msg: u64) -> [u8; NSYM] {
    let data = encode(msg);
    let mut out = [0u8; NSYM];
    for i in 0..NSYM {
        out[i] = SYNC[i] + 2 * data[i];
    }
    out
}

/// The 15-bit callsign hash sent in place of a callsign in a type 3
/// message: Bob Jenkins' public-domain `lookup3` (`hashlittle`), seed 146.
pub fn hash15(call: &str) -> u16 {
    let k = call.as_bytes();
    let rot = |x: u32, r: u32| x.rotate_left(r);
    let init = 0xdead_beefu32
        .wrapping_add(k.len() as u32)
        .wrapping_add(146);
    let (mut a, mut b, mut c) = (init, init, init);
    let word = |s: &[u8]| {
        s.iter()
            .enumerate()
            .fold(0u32, |w, (i, &x)| w | (x as u32) << (8 * i))
    };
    let mut rest = k;
    while rest.len() > 12 {
        a = a.wrapping_add(word(&rest[0..4]));
        b = b.wrapping_add(word(&rest[4..8]));
        c = c.wrapping_add(word(&rest[8..12]));
        a = a.wrapping_sub(c) ^ rot(c, 4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ rot(a, 6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ rot(b, 8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c) ^ rot(c, 16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ rot(a, 19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ rot(b, 4);
        b = b.wrapping_add(a);
        rest = &rest[12..];
    }
    if rest.is_empty() {
        return (c & 32767) as u16;
    }
    a = a.wrapping_add(word(&rest[..rest.len().min(4)]));
    if rest.len() > 4 {
        b = b.wrapping_add(word(&rest[4..rest.len().min(8)]));
    }
    if rest.len() > 8 {
        c = c.wrapping_add(word(&rest[8..]));
    }
    c = (c ^ b).wrapping_sub(rot(b, 14));
    a = (a ^ c).wrapping_sub(rot(c, 11));
    b = (b ^ a).wrapping_sub(rot(a, 25));
    c = (c ^ b).wrapping_sub(rot(b, 16));
    a = (a ^ c).wrapping_sub(rot(c, 4));
    b = (b ^ a).wrapping_sub(rot(a, 14));
    c = (c ^ b).wrapping_sub(rot(b, 24));
    (c & 32767) as u16
}

/// Callsigns heard, by their 15-bit hash.
#[derive(Debug, Default, Clone)]
pub struct CallHash {
    table: HashMap<u16, String>,
}

impl CallHash {
    pub fn insert(&mut self, call: &str) {
        self.table.insert(hash15(call), call.to_string());
    }
    pub fn get(&self, hash: u16) -> Option<&str> {
        self.table.get(&hash).map(|s| s.as_str())
    }
    pub fn knows(&self, call: &str) -> bool {
        self.table.get(&hash15(call)).is_some_and(|c| c == call)
    }
    pub fn len(&self) -> usize {
        self.table.len()
    }
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

/// A decoded message.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Unpacked {
    /// Text in the conventional form: `K1ABC FN42 37`, `PJ4/K1ABC 37`,
    /// `<PJ4/K1ABC> FK52UD 37` (`<...>` when the hash is not known).
    pub text: String,
    /// 1: callsign, 4-character locator, power. 2: compound callsign and
    /// power. 3: hashed callsign, 6-character locator, power.
    pub message_type: u8,
    /// The callsign, when sent in full or known from its hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<String>,
    /// Transmitter power, dBm.
    pub power_dbm: i32,
    /// The callsign hash of a type 3 message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<u16>,
}

fn call_char(n: u32) -> Option<char> {
    match n {
        0..=9 => Some((b'0' + n as u8) as char),
        10..=35 => Some((b'A' + (n - 10) as u8) as char),
        36 => Some(' '),
        _ => None,
    }
}

/// The six characters of the 28-bit callsign field.
fn unpack_call(mut n: u32) -> Option<[char; 6]> {
    let mut c = [' '; 6];
    for slot in (3..6).rev() {
        c[slot] = call_char(n % 27 + 10)?;
        n /= 27;
    }
    c[2] = call_char(n % 10)?;
    n /= 10;
    c[1] = call_char(n % 36)?;
    n /= 36;
    if n > 36 {
        return None;
    }
    c[0] = call_char(n)?;
    Some(c)
}

fn pack_call(call: &str) -> Option<u32> {
    let b = call.as_bytes();
    if b.len() < 2 || b.len() > 6 {
        return None;
    }
    // The third character is always the digit: pad a one-character prefix.
    let padded: Vec<u8> = if b.len() > 2 && b[2].is_ascii_digit() {
        b.to_vec()
    } else if b[1].is_ascii_digit() && b.len() < 6 {
        std::iter::once(b' ').chain(b.iter().copied()).collect()
    } else {
        return None;
    };
    let mut c = [b' '; 6];
    c[..padded.len()].copy_from_slice(&padded);
    let v = |x: u8| match x {
        b'0'..=b'9' => Some((x - b'0') as u32),
        b'A'..=b'Z' => Some((x - b'A') as u32 + 10),
        b' ' => Some(36),
        _ => None,
    };
    let (c0, c1, c2) = (v(c[0])?, v(c[1])?, v(c[2])?);
    if c1 > 35 || c2 > 9 {
        return None;
    }
    let mut n = (c0 * 36 + c1) * 10 + c2;
    for &x in &c[3..] {
        let k = v(x)?;
        if k < 10 {
            return None;
        }
        n = n * 27 + (k - 10);
    }
    Some(n)
}

fn valid_power(p: i32) -> bool {
    (0..=60).contains(&p) && matches!(p % 10, 0 | 3 | 7)
}

/// Pack a type 1 message (`call` of up to six characters with the digit
/// second or third, four-character locator, power in dBm ending 0, 3 or 7).
pub fn pack_type1(call: &str, grid: &str, power_dbm: i32) -> Option<u64> {
    let n = pack_call(call)?;
    let g = grid.as_bytes();
    if g.len() != 4 || !valid_power(power_dbm) {
        return None;
    }
    let l = |x: u8| (b'A'..=b'R').contains(&x).then(|| (x - b'A') as u32);
    let d = |x: u8| x.is_ascii_digit().then(|| (x - b'0') as u32);
    let m = (179 - 10 * l(g[0])? - d(g[2])?) * 180 + 10 * l(g[1])? + d(g[3])?;
    Some(((n as u64) << 22) | (m * 128 + power_dbm as u32 + 64) as u64)
}

/// Unpack 50 message bits. `None` for bit patterns no transmitter sends.
/// A type 1 or 2 message adds its callsign to `hash`; a type 3 message
/// looks its callsign up there.
pub fn unpack(msg: u64, hash: &mut CallHash) -> Option<Unpacked> {
    let n1 = (msg >> 22) as u32 & 0x0FFF_FFFF;
    let n2 = msg as u32 & 0x003F_FFFF;
    let ntype = (n2 & 127) as i32 - 64;
    let chars = unpack_call(n1)?;
    let field: String = chars.iter().collect();
    if ntype >= 0 {
        let call = field.trim().to_string();
        // A callsign has no inner space, at least one letter, and at least
        // three characters.
        if call.len() < 3 || call.contains(' ') || !call.bytes().any(|b| b.is_ascii_uppercase()) {
            return None;
        }
        let nu = ntype % 10;
        if matches!(nu, 0 | 3 | 7) {
            if ntype > 60 {
                return None;
            }
            let m = n2 / 128;
            let (hi, lo) = (m / 180, m % 180);
            if hi > 179 {
                return None;
            }
            let lon = 179 - hi as i32;
            let (l1, d1) = (lon / 10, lon % 10);
            let (l2, d2) = (lo / 10, lo % 10);
            if !(0..18).contains(&l1) || l2 > 17 {
                return None;
            }
            let grid: String = [
                (b'A' + l1 as u8) as char,
                (b'A' + l2 as u8) as char,
                (b'0' + d1 as u8) as char,
                (b'0' + d2 as u8) as char,
            ]
            .iter()
            .collect();
            hash.insert(&call);
            return Some(Unpacked {
                text: format!("{call} {grid} {ntype}"),
                message_type: 1,
                call: Some(call),
                grid: Some(grid),
                power_dbm: ntype,
                hash: None,
            });
        }
        // Type 2: a prefix or suffix rides in the locator field.
        let nadd = match nu {
            1 | 2 => nu,
            4..=6 => nu - 3,
            _ => nu - 7,
        };
        let power = ntype - nadd;
        if !valid_power(power) {
            return None;
        }
        let n3 = n2 / 128 + 32768 * (nadd as u32 - 1);
        let full = if n3 < 60000 {
            let mut p = [' '; 3];
            let mut v = n3;
            for slot in (0..3).rev() {
                p[slot] = call_char(v % 37)?;
                v /= 37;
            }
            if v != 0 {
                return None;
            }
            let prefix: String = p.iter().collect::<String>().trim().to_string();
            if prefix.is_empty() || prefix.contains(' ') {
                return None;
            }
            format!("{prefix}/{call}")
        } else {
            let nc = n3 - 60000;
            match nc {
                0..=35 => format!("{call}/{}", call_char(nc)?),
                36..=125 => format!("{call}/{}{}", (nc - 26) / 10, (nc - 26) % 10),
                _ => return None,
            }
        };
        hash.insert(&full);
        return Some(Unpacked {
            text: format!("{full} {power}"),
            message_type: 2,
            call: Some(full),
            grid: None,
            power_dbm: power,
            hash: None,
        });
    }
    // Type 3: the callsign field holds a six-character locator, rotated.
    let power = -(ntype + 1);
    if !valid_power(power) {
        return None;
    }
    let grid: String = [chars[5], chars[0], chars[1], chars[2], chars[3], chars[4]]
        .iter()
        .collect();
    let g = grid.as_bytes();
    let ok = (b'A'..=b'R').contains(&g[0])
        && (b'A'..=b'R').contains(&g[1])
        && g[2].is_ascii_digit()
        && g[3].is_ascii_digit()
        && (b'A'..=b'X').contains(&g[4])
        && (b'A'..=b'X').contains(&g[5]);
    if !ok {
        return None;
    }
    let h = ((n2 as i32 - ntype - 64) / 128) as u16;
    let call = hash.get(h).map(str::to_string);
    let shown = call
        .as_deref()
        .map_or("<...>".to_string(), |c| format!("<{c}>"));
    Some(Unpacked {
        text: format!("{shown} {grid} {power}"),
        message_type: 3,
        call,
        grid: Some(grid),
        power_dbm: power,
        hash: Some(h),
    })
}

/// Frequency offset of symbol `i` for a drift of `drift_hz` over the whole
/// transmission (linear, zero at the middle) plus a bow of `bow_hz` (the
/// ends that much above the middle; a parabola with zero mean), which is
/// how an oscillator that is still warming up moves.
#[inline]
pub fn drift_at(i: f64, drift_hz: f64, bow_hz: f64) -> f64 {
    let u = (i - 80.5) / NSYM as f64;
    drift_hz * u + bow_hz * (4.0 * u * u - 1.0 / 3.0)
}

/// Unit-amplitude continuous-phase waveform of a symbol sequence, lowest
/// tone at `f0_hz` plus the drift of [`drift_at`], `sps` samples per symbol
/// at `rate`.
pub fn waveform(
    symbols: &[u8; NSYM],
    f0_hz: f64,
    drift_hz: f64,
    bow_hz: f64,
    sps: usize,
    rate: f64,
) -> Vec<Complex<f32>> {
    let mut out = Vec::with_capacity(NSYM * sps);
    let mut phase = 0f64;
    for (i, &s) in symbols.iter().enumerate() {
        for k in 0..sps {
            let f = f0_hz
                + s as f64 * BAUD
                + drift_at(i as f64 + k as f64 / sps as f64 - 0.5, drift_hz, bow_hz);
            out.push(Complex::new(phase.cos() as f32, phase.sin() as f32));
            phase = (phase + std::f64::consts::TAU * f / rate) % std::f64::consts::TAU;
        }
    }
    out
}

/// As [`waveform`], with the frequency of each symbol's middle relative to
/// `f0_hz` given by `track`, and straight lines between.
pub fn waveform_along(
    symbols: &[u8; NSYM],
    f0_hz: f64,
    track: &[f64],
    sps: usize,
    rate: f64,
) -> Vec<Complex<f32>> {
    let mut out = Vec::with_capacity(NSYM * sps);
    let mut phase = 0f64;
    for (i, &s) in symbols.iter().enumerate() {
        for k in 0..sps {
            let x = i as f64 + k as f64 / sps as f64 - 0.5;
            let a = (x.floor().max(0.0) as usize).min(NSYM - 2);
            let t = (x - a as f64).clamp(0.0, 1.0);
            let f = f0_hz + s as f64 * BAUD + track[a] * (1.0 - t) + track[a + 1] * t;
            out.push(Complex::new(phase.cos() as f32, phase.sin() as f32));
            phase = (phase + std::f64::consts::TAU * f / rate) % std::f64::consts::TAU;
        }
    }
    out
}

/// One period of 12 kHz audio holding a transmission of `msg` whose lowest
/// tone is at `f0_hz`, starting `dt_s` after the nominal start.
pub fn synth(msg: u64, f0_hz: f64, drift_hz: f64, dt_s: f64, amplitude: f32) -> Vec<f32> {
    let mut audio = vec![0f32; (PERIOD_S * 12_000.0) as usize];
    let w = waveform(&symbols(msg), f0_hz, drift_hz, 0.0, NSPS, 12_000.0);
    let start = ((NOMINAL_START_S + dt_s) * 12_000.0).round() as isize;
    for (k, z) in w.iter().enumerate() {
        let n = start + k as isize;
        if n >= 0 && (n as usize) < audio.len() {
            audio[n as usize] += amplitude * z.re;
        }
    }
    audio
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Vec<(String, u64, Vec<u8>)> {
        include_str!("../tests/data/wsprcode_vectors.tsv")
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                let mut p = l.split('\t');
                let text = p.next().unwrap().to_string();
                let bits = p
                    .next()
                    .unwrap()
                    .bytes()
                    .fold(0u64, |a, b| (a << 1) | (b - b'0') as u64);
                let data = p.next().unwrap().bytes().map(|b| b - b'0').collect();
                (text, bits, data)
            })
            .collect()
    }

    /// Coding and interleaving give the data symbols `wsprcode` prints.
    #[test]
    fn encode_matches_wsprcode() {
        for (text, bits, data) in vectors() {
            assert_eq!(encode(bits).to_vec(), data, "{text}");
        }
    }

    /// Every message type unpacks to the text `wsprcode` was given.
    #[test]
    fn unpack_matches_wsprcode() {
        let v = vectors();
        assert!(v.len() >= 50);
        let mut hash = CallHash::default();
        // Hashed calls print only once the call has been heard in full.
        for (text, _, _) in &v {
            if let Some(c) = text.strip_prefix('<') {
                hash.insert(c.split('>').next().unwrap());
            }
        }
        for (text, bits, _) in &v {
            let u = unpack(*bits, &mut hash).unwrap_or_else(|| panic!("no unpack: {text}"));
            assert_eq!(&u.text, text);
        }
    }

    #[test]
    fn pack_type1_matches_wsprcode() {
        for (text, bits, _) in vectors() {
            let w: Vec<&str> = text.split(' ').collect();
            if w.len() == 3 && !text.starts_with('<') {
                assert_eq!(
                    pack_type1(w[0], w[1], w[2].parse().unwrap()),
                    Some(bits),
                    "{text}"
                );
            }
        }
    }
}
