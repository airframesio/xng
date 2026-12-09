//! Air-interface summary of each sonde type, for detectors and scanners
//! that want to classify a signal before opening a decoder.
//!
//! `SondeChannelDecoder` already runs every supported type on a channel, so
//! this table is a hint, not a requirement.

/// How data bits map to transmitted symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCoding {
    /// One symbol per bit.
    Nrz,
    /// Two symbols per bit.
    Manchester,
    /// Audio FSK on an FM carrier (bits are tones, not carrier shifts).
    Afsk,
}

/// One sonde type's air interface.
#[derive(Debug, Clone, Copy)]
pub struct SondeType {
    /// Lowercase family, the message `kind`.
    pub kind: &'static str,
    /// Models in this family.
    pub models: &'static str,
    /// Symbols per second on air (Manchester: half-bits).
    pub symbol_rate: f64,
    pub coding: LineCoding,
    /// Sync/header as transmitted, one character per symbol ('0'/'1'),
    /// either polarity.
    pub sync: &'static str,
    /// Approximate occupied bandwidth in Hz.
    pub bandwidth_hz: f64,
    /// Decoded by xng today.
    pub supported: bool,
}

/// Every sonde type xng knows about.
pub const SONDE_TYPES: &[SondeType] = &[
    SondeType {
        kind: "rs41",
        models: "Vaisala RS41-SG, RS41-SGP, RS41-SGM",
        symbol_rate: 4800.0,
        coding: LineCoding::Nrz,
        // 10 B6 CA 11 22 96 12 F8, each byte LSB first.
        sync: "0000100001101101010100111000100001000100011010010100100000011111",
        bandwidth_hz: 9_600.0,
        supported: true,
    },
    SondeType {
        kind: "dfm",
        models: "Graw DFM-06, DFM-09, DFM-09P, DFM-17, PS-15",
        symbol_rate: 2500.0,
        coding: LineCoding::Manchester,
        sync: crate::dfm::RAW_HEADER,
        bandwidth_hz: 12_000.0,
        supported: true,
    },
    SondeType {
        kind: "m10",
        models: "Meteomodem M10 (Trimble and GTop GPS)",
        symbol_rate: 9615.0,
        coding: LineCoding::Manchester,
        sync: crate::m10::RAW_HEADER,
        bandwidth_hz: 20_000.0,
        supported: true,
    },
    SondeType {
        kind: "m20",
        models: "Meteomodem M20",
        symbol_rate: 9600.0,
        coding: LineCoding::Manchester,
        sync: crate::m10::RAW_HEADER,
        bandwidth_hz: 20_000.0,
        supported: true,
    },
    SondeType {
        kind: "imet4",
        models: "InterMet iMet-1-RS, iMet-4",
        symbol_rate: 1200.0,
        coding: LineCoding::Afsk,
        // Bell 202 tones carry UART bytes; a packet starts with SOH 0x01
        // (start bit, 1000 0000, stop bit).
        sync: "0100000001",
        bandwidth_hz: 12_000.0,
        supported: true,
    },
    SondeType {
        kind: "imet54",
        models: "InterMet iMet-54, iMet-50",
        symbol_rate: 4800.0,
        coding: LineCoding::Nrz,
        // UART characters 00 55 24 24 (start bit, LSB first, stop bit).
        sync: crate::imet54::RAW_HEADER,
        bandwidth_hz: 10_000.0,
        supported: true,
    },
    SondeType {
        kind: "lms6",
        models: "Lockheed Martin LMS6-403",
        symbol_rate: 4800.0,
        // Convolutionally coded NRZ (K=7, rate 1/2).
        coding: LineCoding::Nrz,
        // Coded block sync 58 F3 3F B8 after a zero byte.
        sync: crate::lms6::RAW_HEADER,
        bandwidth_hz: 10_000.0,
        supported: true,
    },
    SondeType {
        kind: "mrz",
        models: "Meteo-Radiy MRZ-H1 (MP3-H1)",
        symbol_rate: 2399.0,
        coding: LineCoding::Manchester,
        sync: crate::mrz::RAW_HEADER,
        bandwidth_hz: 12_000.0,
        supported: true,
    },
    SondeType {
        kind: "mts01",
        models: "Meteosis MTS01",
        symbol_rate: 1200.0,
        coding: LineCoding::Nrz,
        // AA AA B4 2B.
        sync: crate::mts01::RAW_HEADER,
        bandwidth_hz: 6_000.0,
        supported: true,
    },
    SondeType {
        kind: "lms6-1680",
        models: "Lockheed Martin LMS6-1680 (1680 MHz; reported as kind lms6)",
        symbol_rate: 9616.0,
        // UART characters (8N1), tones about ±50 kHz.
        coding: LineCoding::Nrz,
        sync: crate::lms6::l1680::RAW_HEADER,
        bandwidth_hz: 150_000.0,
        supported: true,
    },
    SondeType {
        kind: "rs92-ngp",
        models: "Vaisala RS92-NGP (1680 MHz; reported as kind rs92, subtype RS92-NGP; \
                 no weather: its calibration is scrambled)",
        symbol_rate: crate::rs92::BAUD,
        coding: LineCoding::Manchester,
        sync: crate::rs92::RAW_HEADER,
        bandwidth_hz: 36_000.0,
        supported: true,
    },
    SondeType {
        kind: "ims100",
        models: "Meisei iMS-100",
        symbol_rate: 2400.0,
        // Biphase-S: a 1 is two equal chips, a 0 two different ones.
        coding: LineCoding::Manchester,
        // Header 04 9D CE as bits (chips depend on the previous bit).
        sync: crate::meisei::RAW_HEADER,
        bandwidth_hz: 10_000.0,
        supported: true,
    },
    SondeType {
        kind: "rs11g",
        models: "Meisei RS-11G",
        symbol_rate: 2400.0,
        coding: LineCoding::Manchester,
        sync: crate::meisei::RAW_HEADER,
        bandwidth_hz: 8_000.0,
        supported: true,
    },
    SondeType {
        kind: "rs92",
        models: "Vaisala RS92-SGP / RS92-D / RS92-AGP (position needs GPS orbits: \
                 `rs92::set_nav_data`)",
        symbol_rate: crate::rs92::BAUD,
        coding: LineCoding::Manchester,
        // 2A 2A 2A 10 as UART characters.
        sync: crate::rs92::RAW_HEADER,
        bandwidth_hz: 10_000.0,
        supported: true,
    },
    SondeType {
        kind: "srsc50",
        models: "Meteolabor SRS-C50",
        symbol_rate: 2400.0,
        coding: LineCoding::Afsk,
        // `00 FF` as UART characters (tones: 3000 Hz = 1, 4800 Hz = 0).
        sync: crate::srs::RAW_HEADER,
        bandwidth_hz: 16_000.0,
        supported: true,
    },
    SondeType {
        kind: "srsc34",
        models: "Meteolabor SRS-C34",
        symbol_rate: 2400.0,
        coding: LineCoding::Afsk,
        sync: crate::srs::RAW_HEADER,
        bandwidth_hz: 16_000.0,
        supported: true,
    },
    SondeType {
        kind: "wxr301d",
        models: "Weathex WxR-301D (4800 Bd; the PN9 variant runs at 5000 Bd \
                 with sync AA AA AA C1 94)",
        symbol_rate: 4800.0,
        coding: LineCoding::Nrz,
        // AA AA AA 2D D4, MSB first.
        sync: "1010101010101010101010100010110111010100",
        bandwidth_hz: 64_000.0,
        supported: true,
    },
    SondeType {
        kind: "cf06",
        models: "Changfeng CF-06 (600 bit/s pilot sonde)",
        symbol_rate: 599.0,
        coding: LineCoding::Nrz,
        // AA AA 2D D4 2E, MSB first.
        sync: "1010101010101010001011011101010000101110",
        bandwidth_hz: 9_000.0,
        supported: true,
    },
    SondeType {
        kind: "cf06ah",
        models: "Aerospace Newsky CF-06AH (no public recording: tested on synthetic frames)",
        symbol_rate: 2400.0,
        coding: LineCoding::Nrz,
        // AA AA 2D D4 63, each byte LSB first.
        sync: "0101010101010101101101000010101111000110",
        bandwidth_hz: 12_000.0,
        supported: true,
    },
    SondeType {
        kind: "ht03g",
        models: "Huayuntianyi HT03G-1U / GTH3, Changwang GTH family (no public recording: \
                 tested on synthetic frames)",
        symbol_rate: 2400.0,
        coding: LineCoding::Nrz,
        sync: "0101010101010101101101000010101111000110",
        bandwidth_hz: 12_000.0,
        supported: true,
    },
];

/// Look up a type by `kind`.
pub fn by_kind(kind: &str) -> Option<&'static SondeType> {
    SONDE_TYPES.iter().find(|t| t.kind == kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imet54_sync_is_uart_00_55_24_24() {
        let mut bits = String::new();
        for b in [0x00u8, 0x55, 0x24, 0x24] {
            bits.push('0');
            for i in 0..8 {
                bits.push(if (b >> i) & 1 == 1 { '1' } else { '0' });
            }
            bits.push('1');
        }
        assert_eq!(by_kind("imet54").unwrap().sync, bits);
    }

    #[test]
    fn kinds_are_unique() {
        let mut k: Vec<_> = SONDE_TYPES.iter().map(|t| t.kind).collect();
        k.sort();
        k.dedup();
        assert_eq!(k.len(), SONDE_TYPES.len());
    }

    #[test]
    fn rs41_sync_matches_framer() {
        let t = by_kind("rs41").unwrap();
        let mut bits = String::new();
        for b in crate::framer::SYNC_BYTES {
            for i in 0..8 {
                bits.push(if (b >> i) & 1 == 1 { '1' } else { '0' });
            }
        }
        assert_eq!(t.sync, bits);
    }
}
