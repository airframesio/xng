//! Corpus tests: an off-air BLE capture, and Bluetooth Classic packets
//! whose encoding an independent implementation (libbtbb) has confirmed.
//! See tests/data/README.md for where each file came from.

use xng_mode_bluetooth::classic::{self, Payload, SyncTable};
use xng_mode_bluetooth::{read_iq, BleChannelDecoder};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

#[test]
fn offair_ble_capture_decodes_every_packet() {
    let iq = read_iq(&data("btle_offair_ch37_4msps.cs8"), "cs8").unwrap();
    for (repair, chunk) in [(true, 4096), (false, 1000), (true, iq.len())] {
        let mut dec = BleChannelDecoder::for_channel(4e6, 0.0, 37).unwrap();
        dec.set_repair(repair);
        let mut frames = Vec::new();
        for part in iq.chunks(chunk) {
            frames.extend(dec.process(part));
        }
        frames.extend(dec.flush());
        let seen: Vec<(String, String)> = frames
            .iter()
            .map(|f| {
                assert!(f.report.crc_ok);
                assert_eq!(f.repaired_bits, 0, "a strong capture needs no repair");
                assert_eq!(f.report.pdu_type, xng_mode_bluetooth::ble::PduType::AdvInd);
                assert!(f.freq_offset_hz.abs() < 5_000.0, "offset {}", f.freq_offset_hz);
                (
                    f.report.adv_addr.as_ref().map(xng_mode_bluetooth::ble::format_addr).unwrap_or_default(),
                    xng_mode_bluetooth::ble::ad::local_name(&f.report.adv_data).unwrap_or_default(),
                )
            })
            .collect();
        let want = |n: u8| (format!("01:23:45:67:89:0{n}"), format!("hackrf-solo-btle-tx {n}"));
        assert_eq!(seen, vec![want(2), want(3), want(0)], "repair {repair}, chunk {chunk}");
    }
}

#[test]
fn classic_vectors_confirmed_by_libbtbb_decode() {
    let text = String::from_utf8(data("classic_vectors_libbtbb.txt")).unwrap();
    let table = SyncTable::new();
    let mut n = 0;
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (name, lap, uap, clk6, ptype) = (
            f[0],
            u32::from_str_radix(f[1], 16).unwrap(),
            u8::from_str_radix(f[2], 16).unwrap(),
            u8::from_str_radix(f[3], 16).unwrap(),
            f[4].parse::<u8>().unwrap(),
        );
        let bits: Vec<u8> = f[5].bytes().map(|b| b - b'0').collect();
        // The sync word sits after the 4-bit preamble.
        let sync = bits[4..68].iter().enumerate().fold(0u64, |a, (i, &b)| a | (b as u64) << i);
        assert_eq!(table.check(sync), (lap, 0), "{name}");
        if ptype == 255 {
            assert_eq!(bits.len(), 68, "{name}: an ID packet is the access code alone");
            n += 1;
            continue;
        }
        // With the UAP known, the whitening seed follows from the HEC.
        let known = classic::decode_packet(&bits[72..], Some(uap));
        let hit = known.iter().find(|d| d.clk6 == clk6).unwrap_or_else(|| panic!("{name}: no decode"));
        assert_eq!(hit.header.packet_type, ptype, "{name}");
        // Without it, a payload CRC singles out the right seed and UAP.
        if ptype >= 2 {
            assert!(hit.crc_ok, "{name}");
            assert!(!matches!(hit.payload, Payload::None), "{name}");
            let blind = classic::decode_packet(&bits[72..], None);
            let confirmed: Vec<_> = blind.iter().filter(|d| d.crc_ok).collect();
            assert_eq!(confirmed.len(), 1, "{name}");
            assert_eq!((confirmed[0].uap, confirmed[0].clk6), (uap, clk6), "{name}");
            assert_eq!(confirmed[0].payload, hit.payload, "{name}");
        }
        n += 1;
    }
    assert_eq!(n, 17);
}
