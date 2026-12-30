//! How the settings lie in flash: two sectors written in turn, so that power
//! lost during a write costs the change and not the settings.
//!
//! `"XNGM"`, sequence number, length, CRC-32 of all of these and the data,
//! then the data; integers are little-endian.

use alloc::vec::Vec;

pub const SECTOR: usize = 4096;
/// Where the two sectors are: the `settings` partition of
/// `mini/partitions.csv`, behind everything a firmware image writes.
pub const FLASH_OFFSET: u32 = 0x3D_0000;
const HEADER: usize = 16;
const MAGIC: &[u8] = b"XNGM";

fn crc32(parts: &[&[u8]]) -> u32 {
    !parts.iter().flat_map(|p| p.iter()).fold(!0, |crc, b| {
        (0..8).fold(crc ^ *b as u32, |c, _| c >> 1 ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 })
    })
}

/// `None` when the data does not fit a sector.
pub fn encode(sequence: u32, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > SECTOR - HEADER {
        return None;
    }
    let mut out = [MAGIC, &sequence.to_le_bytes(), &(data.len() as u32).to_le_bytes()].concat();
    out.extend(crc32(&[&out, data]).to_le_bytes());
    out.extend(data);
    // Flash is written in words.
    out.resize(out.len().next_multiple_of(4), 0xFF);
    Some(out)
}

/// Sequence number and data of a sector, if it holds a whole record.
pub fn decode(sector: &[u8]) -> Option<(u32, &[u8])> {
    let word = |at: usize| Some(u32::from_le_bytes(sector.get(at..at + 4)?.try_into().ok()?));
    let data = sector.get(HEADER..HEADER.checked_add(word(8)? as usize)?)?;
    (sector.starts_with(MAGIC) && crc32(&[&sector[..12], data]) == word(12)?).then_some((word(4)?, data))
}

/// The newer of two sectors: its data, and where to write what comes next.
pub fn newest<'a>(sectors: [&'a [u8]; 2]) -> (Option<&'a [u8]>, Next) {
    let first = Next { sector: 0, sequence: 1 };
    let found = sectors.iter().enumerate().filter_map(|(i, s)| decode(s).map(|(seq, data)| (seq, i, data)));
    match found.max_by_key(|f| f.0) {
        Some((sequence, i, data)) => (Some(data), Next { sector: 1 - i, sequence: sequence.wrapping_add(1) }),
        None => (None, first),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Next {
    pub sector: usize,
    pub sequence: u32,
}

impl Next {
    pub fn after_write(self) -> Self {
        Self { sector: 1 - self.sector, sequence: self.sequence.wrapping_add(1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_is_the_usual_one() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn a_cut_write_leaves_the_older_settings() {
        let blank = [0xFF; 64];
        assert_eq!(newest([&blank, &blank]), (None, Next { sector: 0, sequence: 1 }));
        let old = encode(1, b"old").unwrap();
        let new = encode(2, b"newer").unwrap();
        assert_eq!(newest([&old, &blank]), (Some(&b"old"[..]), Next { sector: 1, sequence: 2 }));
        assert_eq!(newest([&old, &new]), (Some(&b"newer"[..]), Next { sector: 0, sequence: 3 }));
        for n in 0..HEADER + 5 {
            let mut cut = new.clone();
            cut[n..].fill(0xFF);
            assert_eq!(newest([&old, &cut]).0, Some(&b"old"[..]), "{n}");
        }
        assert_eq!(encode(1, &[0; SECTOR]), None);
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn the_partition_table_agrees() {
        let table = include_str!("../../../partitions.csv");
        let row = table.lines().find(|l| l.starts_with("settings,")).unwrap();
        let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).unwrap();
        let f: Vec<&str> = row.split(',').collect();
        assert_eq!((hex(f[3]), hex(f[4])), (FLASH_OFFSET as usize, 2 * SECTOR));
    }
}
