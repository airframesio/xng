//! Cypress FX3 firmware images and the boot loader's RAM download.
//!
//! The RX-888 keeps no firmware: its FX3 USB controller powers up in the
//! ROM boot loader (USB 04b4:00f3) and waits for a program. The image format
//! and the download request are Cypress's, from application note AN76405
//! ("EZ-USB FX3 Boot Options", the boot image format and USB boot sections):
//!
//! - bytes 0-1 `"CY"`, byte 2 image control, byte 3 image type (`0xB0`: a
//!   normal firmware binary with checksum);
//! - then sections: length in 32-bit words, load address, the data; a
//!   section of length zero ends the list and its address is the entry point;
//! - then a 32-bit checksum: the wrapping sum of every data word.
//!
//! Download is vendor request `0xA0` with the address split across wValue
//! (low half) and wIndex (high half); the same request with no data jumps to
//! the entry point.

/// Vendor request of the FX3 boot loader: write RAM / jump.
pub const REQ_RW_INTERNAL: u8 = 0xA0;
/// Bytes per download request (AN76405's host code uses 2 KiB; the boot
/// loader takes at most 4 KiB).
pub const MAX_WRITE: usize = 2048;

#[derive(Debug, PartialEq)]
pub struct Image {
    /// `(load address, data)`.
    pub sections: Vec<(u32, Vec<u8>)>,
    pub entry: u32,
}

fn word(img: &[u8], at: usize) -> Result<u32, String> {
    img.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
        .ok_or_else(|| "the image is cut short".to_string())
}

/// Read and check a firmware image.
pub fn parse(img: &[u8]) -> Result<Image, String> {
    if img.len() < 4 || &img[..2] != b"CY" {
        return Err("not an FX3 firmware image (no CY signature)".into());
    }
    if img[2] & 1 != 0 {
        return Err("the image holds no executable code".into());
    }
    if img[3] != 0xB0 {
        return Err(format!("unsupported FX3 image type 0x{:02X}", img[3]));
    }
    let (mut at, mut sum, mut sections) = (4, 0u32, Vec::new());
    let entry = loop {
        let (words, addr) = (word(img, at)? as usize, word(img, at + 4)?);
        at += 8;
        if words == 0 {
            break addr;
        }
        let data = words.checked_mul(4).and_then(|n| img.get(at..at.checked_add(n)?));
        let data = data.ok_or("the image is cut short")?;
        sum = data.as_chunks::<4>().0.iter().fold(sum, |s, w| s.wrapping_add(u32::from_le_bytes(*w)));
        sections.push((addr, data.to_vec()));
        at += data.len();
    };
    let want = word(img, at)?;
    if sum != want {
        return Err(format!("checksum mismatch (image says {want:08x}, data sums to {sum:08x})"));
    }
    if sections.is_empty() {
        return Err("the image has no sections".into());
    }
    Ok(Image { sections, entry })
}

/// Send the image through `write(address, data)`, one request at a time,
/// ending with the empty write to the entry address that starts it.
pub fn download<E>(img: &Image, mut write: impl FnMut(u32, &[u8]) -> Result<(), E>) -> Result<(), E> {
    for (addr, data) in &img.sections {
        for (k, chunk) in data.chunks(MAX_WRITE).enumerate() {
            write(addr + (k * MAX_WRITE) as u32, chunk)?;
        }
    }
    write(img.entry, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(sections: &[(u32, Vec<u8>)], entry: u32) -> Vec<u8> {
        let mut out = vec![b'C', b'Y', 0x1C, 0xB0];
        let mut sum = 0u32;
        for (addr, data) in sections {
            out.extend(((data.len() / 4) as u32).to_le_bytes());
            out.extend(addr.to_le_bytes());
            out.extend(data);
            for w in data.as_chunks::<4>().0 {
                sum = sum.wrapping_add(u32::from_le_bytes(*w));
            }
        }
        out.extend(0u32.to_le_bytes());
        out.extend(entry.to_le_bytes());
        out.extend(sum.to_le_bytes());
        out
    }

    #[test]
    fn an_image_parses_and_downloads_in_order() {
        let big: Vec<u8> = (0..5000u32).flat_map(|k| (k.wrapping_mul(0x9E37_79B9)).to_le_bytes()).collect();
        let secs = vec![(0x4000_3000, vec![1, 2, 3, 4, 5, 6, 7, 8]), (0x4001_0000, big.clone())];
        let img = parse(&image(&secs, 0x4000_3001)).unwrap();
        assert_eq!(img, Image { sections: secs, entry: 0x4000_3001 });
        let mut writes = Vec::new();
        download(&img, |a, d| {
            writes.push((a, d.len()));
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(writes[0], (0x4000_3000, 8));
        assert_eq!(writes[1], (0x4001_0000, 2048));
        assert_eq!(writes[2], (0x4001_0800, 2048));
        assert_eq!(*writes.last().unwrap(), (0x4000_3001, 0), "the jump comes last");
        assert_eq!(writes.iter().map(|w| w.1).sum::<usize>(), 8 + big.len());
    }

    #[test]
    fn damaged_images_are_refused() {
        let good = image(&[(0x4000_0000, vec![9; 64])], 0x4000_0000);
        assert!(parse(&good).is_ok());
        let mut bad = good.clone();
        bad[20] ^= 1;
        assert!(parse(&bad).unwrap_err().contains("checksum"));
        assert!(parse(&good[..good.len() - 5]).unwrap_err().contains("cut short"));
        assert!(parse(b"MZ\0\0").unwrap_err().contains("CY"));
        let mut bad = good.clone();
        bad[3] = 0xB2;
        assert!(parse(&bad).unwrap_err().contains("type"));
        // A length that runs past the end must not panic or wrap.
        let mut bad = good;
        bad[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&bad).is_err());
    }

    /// With `XNG_RX888_FIRMWARE` pointing at a real `SDDC_FX3.img`, check it
    /// reads as one.
    #[test]
    fn the_real_firmware_image_parses_when_given() {
        let Some(path) = std::env::var_os("XNG_RX888_FIRMWARE") else { return };
        let img = parse(&std::fs::read(path).unwrap()).unwrap();
        assert!(img.sections.iter().map(|s| s.1.len()).sum::<usize>() > 50_000);
    }
}
