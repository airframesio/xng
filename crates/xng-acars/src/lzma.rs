//! LZMA decoder for the "alone" format (13-byte header: properties,
//! dictionary size, unpacked size), as MIAM CORE v2 compression 2 carries
//! it. Same behavior as acars-decoder-typescript `lib/utils/lzma.ts`.

/// Most bytes a stream may unpack to; message bodies are a few kilobytes.
pub const MAX_OUTPUT: usize = 1 << 20;

const N_STATES: usize = 12;
const POS_BITS_MAX: usize = 4;
const END_POS_MODEL: u32 = 14;
const FULL_DISTANCES: usize = 128;
const ALIGN_BITS: u32 = 4;

/// Why a stream could not be read at all.
#[derive(Debug, Clone, PartialEq)]
pub enum LzmaError {
    ShortHeader,
    BadProperties,
    SizeTooLarge,
    BadStreamStart,
    RepAtStart,
    BadDistance,
    OutputTooLarge,
}

enum Stop {
    Truncated,
    Error(LzmaError),
}

impl From<LzmaError> for Stop {
    fn from(e: LzmaError) -> Self {
        Stop::Error(e)
    }
}

struct Rc<'a> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl Rc<'_> {
    fn next(&mut self) -> Result<u8, Stop> {
        let b = *self.src.get(self.pos).ok_or(Stop::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    fn norm(&mut self) -> Result<(), Stop> {
        if self.range < 0x0100_0000 {
            self.range <<= 8;
            self.code = (self.code << 8) | self.next()? as u32;
        }
        Ok(())
    }

    fn bit(&mut self, p: &mut [u16], i: usize) -> Result<u32, Stop> {
        let v = p[i];
        let bound = (self.range >> 11).wrapping_mul(v as u32);
        let b = if self.code < bound {
            p[i] = v + ((2048 - v) >> 5);
            self.range = bound;
            0
        } else {
            p[i] = v - (v >> 5);
            self.code = self.code.wrapping_sub(bound);
            self.range = self.range.wrapping_sub(bound);
            1
        };
        self.norm()?;
        Ok(b)
    }

    fn direct(&mut self, n: u32) -> Result<u32, Stop> {
        let mut r = 0u32;
        for _ in 0..n {
            self.range >>= 1;
            let mut t = 0;
            if self.code >= self.range {
                self.code = self.code.wrapping_sub(self.range);
                t = 1;
            }
            self.norm()?;
            r = r.wrapping_mul(2).wrapping_add(t);
        }
        Ok(r)
    }

    fn tree(&mut self, p: &mut [u16], off: usize, bits: u32) -> Result<u32, Stop> {
        let mut m = 1usize;
        for _ in 0..bits {
            m = (m << 1) + self.bit(p, off + m)? as usize;
        }
        Ok((m - (1 << bits)) as u32)
    }

    fn rtree(&mut self, p: &mut [u16], off: usize, bits: u32) -> Result<u32, Stop> {
        let (mut m, mut s) = (1usize, 0u32);
        for i in 0..bits {
            let b = self.bit(p, off + m)?;
            m = (m << 1) + b as usize;
            s |= b << i;
        }
        Ok(s)
    }
}

struct LenCoder {
    choice: Vec<u16>,
    low: Vec<u16>,
    mid: Vec<u16>,
    high: Vec<u16>,
}

impl LenCoder {
    fn new() -> Self {
        Self {
            choice: vec![1024; 2],
            low: vec![1024; 16 << 3],
            mid: vec![1024; 16 << 3],
            high: vec![1024; 256],
        }
    }

    fn decode(&mut self, rc: &mut Rc, ps: usize) -> Result<u32, Stop> {
        if rc.bit(&mut self.choice, 0)? == 0 {
            return rc.tree(&mut self.low, ps << 3, 3);
        }
        if rc.bit(&mut self.choice, 1)? == 0 {
            return Ok(8 + rc.tree(&mut self.mid, ps << 3, 3)?);
        }
        Ok(16 + rc.tree(&mut self.high, 0, 8)?)
    }
}

/// Decompresses LZMA-alone data. The flag is false when the input stops
/// before the stream ends, or the stream ends before the size its header
/// gives; the bytes then hold what was decoded so far.
pub fn decode_alone(src: &[u8], max_output: usize) -> Result<(Vec<u8>, bool), LzmaError> {
    if src.len() < 13 {
        return Err(LzmaError::ShortHeader);
    }
    let mut d = src[0] as usize;
    if d >= 9 * 5 * 5 {
        return Err(LzmaError::BadProperties);
    }
    let lc = d % 9;
    d /= 9;
    let lp = d % 5;
    let pb = d / 5;
    let dict_size = u32::from_le_bytes([src[1], src[2], src[3], src[4]]).max(1 << 12);
    let size_known = src[5..13].iter().any(|&b| b != 0xFF);
    let mut unpack = 0usize;
    if size_known {
        let declared =
            u64::from_le_bytes(src[5..13].try_into().map_err(|_| LzmaError::ShortHeader)?);
        // Compared as u64 first: on 32-bit targets usize cannot hold every declared size.
        if declared > max_output as u64 {
            return Err(LzmaError::SizeTooLarge);
        }
        unpack = declared as usize;
    }

    let mut out: Vec<u8> = Vec::new();
    let mut rc = Rc {
        src,
        pos: 13,
        range: 0xFFFF_FFFF,
        code: 0,
    };
    let run = |rc: &mut Rc, out: &mut Vec<u8>| -> Result<bool, Stop> {
        if rc.next()? != 0 {
            return Err(LzmaError::BadStreamStart.into());
        }
        for _ in 0..4 {
            rc.code = (rc.code << 8) | rc.next()? as u32;
        }
        if rc.code == rc.range {
            return Err(LzmaError::BadStreamStart.into());
        }

        let mut lit = vec![1024u16; 0x300 << (lc + lp)];
        let mut is_match = vec![1024u16; N_STATES << POS_BITS_MAX];
        let mut is_rep = vec![1024u16; N_STATES];
        let mut is_rep_g0 = vec![1024u16; N_STATES];
        let mut is_rep_g1 = vec![1024u16; N_STATES];
        let mut is_rep_g2 = vec![1024u16; N_STATES];
        let mut is_rep0_long = vec![1024u16; N_STATES << POS_BITS_MAX];
        let mut pos_slot = vec![1024u16; 4 << 6];
        let mut pos_dec = vec![1024u16; 1 + FULL_DISTANCES - END_POS_MODEL as usize];
        let mut align = vec![1024u16; 1 << ALIGN_BITS];
        let mut len_c = LenCoder::new();
        let mut rep_len_c = LenCoder::new();

        let (mut state, mut rep0, mut rep1, mut rep2, mut rep3) = (0usize, 0u32, 0u32, 0u32, 0u32);
        let pb_mask = (1usize << pb) - 1;
        let lp_mask = (1usize << lp) - 1;
        let back = |out: &Vec<u8>, dist: u32| out[out.len() - dist as usize - 1];
        let put = |out: &mut Vec<u8>, b: u8| -> Result<(), Stop> {
            if out.len() >= max_output {
                return Err(LzmaError::OutputTooLarge.into());
            }
            out.push(b);
            Ok(())
        };

        loop {
            if size_known && out.len() >= unpack {
                return Ok(true);
            }
            let ps = out.len() & pb_mask;
            if rc.bit(&mut is_match, (state << POS_BITS_MAX) + ps)? == 0 {
                let prev = out.last().copied().unwrap_or(0) as usize;
                let base = 0x300 * (((out.len() & lp_mask) << lc) + (prev >> (8 - lc)));
                let mut sym = 1usize;
                if state >= 7 {
                    let mut mb = back(out, rep0) as usize;
                    loop {
                        let m = (mb >> 7) & 1;
                        mb <<= 1;
                        let b = rc.bit(&mut lit, base + ((1 + m) << 8) + sym)? as usize;
                        sym = (sym << 1) | b;
                        if m != b || sym >= 0x100 {
                            break;
                        }
                    }
                }
                while sym < 0x100 {
                    sym = (sym << 1) | rc.bit(&mut lit, base + sym)? as usize;
                }
                put(out, (sym - 0x100) as u8)?;
                state = if state < 4 {
                    0
                } else if state < 10 {
                    state - 3
                } else {
                    state - 6
                };
                continue;
            }
            let mut len;
            if rc.bit(&mut is_rep, state)? == 1 {
                if out.is_empty() {
                    return Err(LzmaError::RepAtStart.into());
                }
                if rc.bit(&mut is_rep_g0, state)? == 0 {
                    if rc.bit(&mut is_rep0_long, (state << POS_BITS_MAX) + ps)? == 0 {
                        state = if state < 7 { 9 } else { 11 };
                        let b = back(out, rep0);
                        put(out, b)?;
                        continue;
                    }
                } else {
                    let dist;
                    if rc.bit(&mut is_rep_g1, state)? == 0 {
                        dist = rep1;
                    } else {
                        if rc.bit(&mut is_rep_g2, state)? == 0 {
                            dist = rep2;
                        } else {
                            dist = rep3;
                            rep3 = rep2;
                        }
                        rep2 = rep1;
                    }
                    rep1 = rep0;
                    rep0 = dist;
                }
                len = rep_len_c.decode(rc, ps)?;
                state = if state < 7 { 8 } else { 11 };
            } else {
                rep3 = rep2;
                rep2 = rep1;
                rep1 = rep0;
                len = len_c.decode(rc, ps)?;
                state = if state < 7 { 7 } else { 10 };
                let ls = len.min(3) as usize;
                let slot = rc.tree(&mut pos_slot, ls << 6, 6)?;
                if slot < 4 {
                    rep0 = slot;
                } else {
                    let nb = (slot >> 1) - 1;
                    let mut dist = (2 | (slot & 1)).wrapping_shl(nb);
                    if slot < END_POS_MODEL {
                        dist = dist.wrapping_add(rc.rtree(
                            &mut pos_dec,
                            (dist - slot) as usize,
                            nb,
                        )?);
                    } else {
                        dist = dist
                            .wrapping_add(rc.direct(nb - ALIGN_BITS)?.wrapping_mul(16))
                            .wrapping_add(rc.rtree(&mut align, 0, ALIGN_BITS)?);
                    }
                    rep0 = dist;
                }
                if rep0 == 0xFFFF_FFFF {
                    // end marker: whole only if it gave the declared size
                    return Ok(!size_known || out.len() == unpack);
                }
                if rep0 >= dict_size || rep0 as usize >= out.len() {
                    return Err(LzmaError::BadDistance.into());
                }
            }
            len += 2;
            // A match that runs past the declared size is not a whole symbol.
            if size_known && out.len() + len as usize > unpack {
                return Err(LzmaError::OutputTooLarge.into());
            }
            for _ in 0..len {
                let b = back(out, rep0);
                put(out, b)?;
            }
        }
    };
    match run(&mut rc, &mut out) {
        Ok(complete) => Ok((out, complete)),
        Err(Stop::Truncated) => Ok((out, false)),
        Err(Stop::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `lzma.compress(..., format=lzma.FORMAT_ALONE)` (Python): unknown size,
    // end marker.
    const HELLO: &[u8] = &[
        0x5d, 0x00, 0x00, 0x80, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x24,
        0x11, 0x45, 0xcf, 0x72, 0xd9, 0x4f, 0x7f, 0x35, 0xc5, 0xa3, 0xff, 0xff, 0x78, 0xa4, 0x00,
        0x00,
    ];
    const LONG_TEXT: &str = "N38127E02349305031318M053285041 /WD380,ABCDE,230028.FGHIJ,231030ALPHAN38127E02349305031318M053285041{\"fnr\":{\"a\":\"LH\",\"n\":906}} ALPHA/WD380,ABCDE,230028.FGHIJ,231030,ALPHA ALPHA,ALPHABRAVO{\"fnr\":{\"a\":\"LH\",\"n\":906}},ALPHA ALPHA N38127E02349305031318M053285041,BRAVO{\"fnr\":{\"a\":\"LH\",\"n\":906}}.{\"fnr\":{\"a\":\"LH\",\"n\":906}} ALPHA N38127E02349305031318M053285041{\"fnr\":{\"a\":\"LH\",\"n\":906}}{\"fnr\":{\"a\":\"LH\",\"n\":906}}{\"fnr\":{\"a\":\"LH\",\"n\":906}} /WD380,ABCDE,230028.FGHIJ,231030,N38127E02349305031318M053285041,{\"fnr\":{\"a\":\"LH\",\"n\":906}},N38127E02349305031318M053285041.BRAVO \n ALPHA.{\"fnr\":{\"a\":\"LH\",\"n\":906}},N38127E02349305031318M053285041,N38127E02349305031318M053285041ALPHA,BRAVO.BRAVO,/WD380,ABCDE,230028.FGHIJ,231030\n{\"fnr\":{\"a\":\"LH\",\"n\":906}}.N38127E02349305031318M053285041.{\"fnr\":{\"a\":\"LH\",\"n\":906}},{\"fnr\":{\"a\":\"LH\",\"n\":906}},ALPHAN38127E02349305031318M053285041,\nALPHA.\n,N38127E02349305031318M053285041,\n.ALPHA,N38127E02349305031318M053285041 {\"fnr\":{\"a\":\"LH\",\"n\":906}}/WD380,ABCDE,230028.FGHIJ,231030BRAVO.BRAVO /WD380,ABCDE,230028.FGHIJ,231030,/WD380,ABCDE,230028.FGHIJ,231030BRAVO,/WD380,ABCDE,230028.FGHIJ,231030.BRAVO,{\"fnr\":{\"a\":\"LH\",\"n\":906}}.\n,N38127E02349305031318M053285041,BRAVO ALPHA BRAVO \n ALPHA,{\"fnr\":{\"a\":\"LH\",\"n\":906}} N38127E02349305031318M053285041.ALPHA /WD380,ABCDE,230028.FGHIJ,231030.{\"fnr\":{\"a\":\"LH\",\"n\":906}}.BRAVO/WD380,ABCDE,230028.FGHIJ,231030,/WD380,ABCDE,230028.FGHIJ,231030,/WD380,ABCDE,230028.FGHIJ,231030/WD380,ABCDE,230028.FGHIJ,231030,ALPHA ALPHA /WD380,ABCDE,230028.FGHIJ,231030 ALPHA.{\"fnr\":{\"a\":\"LH\",\"n\":906}}ALPHA{\"fnr\":{\"a\":\"LH\",\"n\":906}} {\"fnr\":{\"a\":\"LH\",\"n\":906}}N38127E02349305031318M053285041ALPHA {\"fnr\":{\"a\":\"LH\",\"n\":906}},BRAVO.N38127E02349305031318M053285041./WD380,ABCDE,230028.FGHIJ,231030ALPHA,/WD380,ABCDE,230028.FGHIJ,231030,/WD380,ABCDE,230028.FGHIJ,231030.ALPHA ALPHA.\n./WD380,ABCDE,230028.FGHIJ,231030 {\"fnr\":{\"a\":\"LH\",\"n\":906}}BRAVO.BRAVO{\"fnr\":{\"a\":\"LH\",\"n\":906}}.\n\n.{\"fnr\":{\"a\":\"LH\",\"n\":906}}.BRAVO.BRAVO.\n {\"fnr\":{\"a\":\"LH\",\"n\":906}} BRAVO,\n BRAVO,N38127E02349305031318M053285041ALPHA./WD380,ABCDE,230028.FGHIJ,231030.BRAVO./WD380,ABCDE,230028.FGHIJ,231030.N38127E02349305031318M053285041BRAVO";
    const LONG: &[u8] = &[
        0x5d, 0x00, 0x00, 0x80, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x27,
        0x0c, 0xc3, 0x03, 0x32, 0xeb, 0xdd, 0x0d, 0x2b, 0x9d, 0x96, 0xa0, 0xda, 0x5c, 0x07, 0x91,
        0x27, 0xbe, 0x3e, 0x77, 0xee, 0x4b, 0x06, 0xdd, 0xb2, 0x08, 0x91, 0xfb, 0x9a, 0xd9, 0xac,
        0x71, 0x99, 0xaf, 0x15, 0xba, 0x16, 0x0a, 0x0e, 0xf3, 0x72, 0x7f, 0x3d, 0x18, 0x7d, 0x9b,
        0xe8, 0x69, 0xd7, 0x05, 0x03, 0x9d, 0xd3, 0xde, 0x49, 0x43, 0x6b, 0xcd, 0xd3, 0xaa, 0xc5,
        0xc7, 0xab, 0x68, 0x6b, 0x0d, 0x59, 0x64, 0x5d, 0x78, 0x75, 0x17, 0xa2, 0x72, 0x84, 0x72,
        0xda, 0x9d, 0x8b, 0x93, 0x3f, 0xa0, 0x45, 0xfa, 0x6b, 0x62, 0x16, 0xeb, 0x56, 0xda, 0x5d,
        0x72, 0xdd, 0xfd, 0xca, 0xea, 0xcb, 0xe4, 0xd1, 0xa0, 0xdd, 0x74, 0x09, 0x0d, 0x02, 0xaf,
        0x2d, 0x6a, 0xa6, 0x1b, 0x5b, 0x5b, 0x67, 0x4d, 0x66, 0xea, 0xaf, 0xc8, 0x2f, 0xfd, 0x28,
        0x9e, 0xd6, 0x87, 0x7b, 0xab, 0x13, 0x51, 0x5f, 0x67, 0x88, 0x5f, 0x0e, 0x43, 0xd6, 0x6c,
        0x6a, 0x68, 0xda, 0x6f, 0x97, 0x3e, 0x82, 0x6e, 0xbb, 0xa6, 0x1d, 0x2b, 0x99, 0x66, 0x1b,
        0x9b, 0x7a, 0xbc, 0x82, 0x6e, 0x5b, 0xb5, 0xb3, 0xed, 0xe1, 0x36, 0xb3, 0x43, 0x12, 0xa0,
        0xfd, 0x81, 0x55, 0xd1, 0x2f, 0x2c, 0xd9, 0x7b, 0x28, 0x45, 0xb9, 0xde, 0xc8, 0x41, 0x6d,
        0x1c, 0x82, 0x4f, 0xc7, 0xb6, 0xa4, 0x23, 0x75, 0xd9, 0xc9, 0xe3, 0x46, 0x69, 0xf6, 0xb8,
        0x25, 0xe4, 0x16, 0x95, 0x5b, 0x5b, 0x51, 0x3d, 0x53, 0x38, 0x83, 0x91, 0x40, 0x91, 0xda,
        0x62, 0x23, 0x38, 0x2f, 0xce, 0x4d, 0xda, 0xab, 0x5a, 0x07, 0x7d, 0x3f, 0xd3, 0x6b, 0xd2,
        0x66, 0x82, 0xdf, 0x8d, 0x37, 0xf7, 0xaf, 0x4b, 0xaa, 0x3a, 0xac, 0xca, 0xe5, 0x37, 0x10,
        0x44, 0xe4, 0x9d, 0xba, 0xe7, 0xfa, 0x68, 0x5a, 0x92, 0x6b, 0x2d, 0x04, 0x80, 0x97, 0x3e,
        0x89, 0xa7, 0x7d, 0x2f, 0xc3, 0xbc, 0x05, 0x20, 0x0c, 0x9b, 0x3c, 0x31, 0xa4, 0xbf, 0x39,
        0x2c, 0xad, 0xca, 0x2b, 0x61, 0xfe, 0xad, 0xb6, 0xee, 0xc2, 0x22, 0x5e, 0x5f, 0xb1, 0xe4,
        0x02, 0xe0, 0xf3, 0x7d, 0x16, 0xcb, 0x67, 0x2c, 0x3a, 0xd8, 0x53, 0x33, 0x86, 0x21, 0x1b,
        0xb8, 0x0a, 0x90, 0x7e, 0xa9, 0x1e, 0x55, 0x7f, 0x0c, 0x06, 0x32, 0x22, 0xff, 0xfd, 0xf7,
        0x4c, 0x5c,
    ];

    #[test]
    fn decodes_and_reports_cut_streams() {
        let (data, complete) = decode_alone(HELLO, MAX_OUTPUT).unwrap();
        assert_eq!(data, b"HELLO HELLO HELLO");
        assert!(complete);
        let (data, complete) = decode_alone(&HELLO[..HELLO.len() - 6], MAX_OUTPUT).unwrap();
        assert!(!complete);
        assert!(b"HELLO HELLO HELLO".starts_with(&data));
        assert_eq!(
            decode_alone(&HELLO[..10], MAX_OUTPUT),
            Err(LzmaError::ShortHeader)
        );
        let (data, complete) = decode_alone(LONG, MAX_OUTPUT).unwrap();
        assert_eq!(data, LONG_TEXT.as_bytes());
        assert!(complete);
        // with the size in the header instead of the end marker
        let mut sized = LONG.to_vec();
        sized[5..13].copy_from_slice(&(LONG_TEXT.len() as u64).to_le_bytes());
        let (data, complete) = decode_alone(&sized, MAX_OUTPUT).unwrap();
        assert_eq!(data, LONG_TEXT.as_bytes());
        assert!(complete);
        assert_eq!(decode_alone(&sized, 100), Err(LzmaError::SizeTooLarge));
    }
}
