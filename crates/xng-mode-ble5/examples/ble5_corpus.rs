//! Corpus tool for the PDU layer, to compare xng with other dissectors on
//! the same packets.
//!
//! ble5_corpus gen OUT.pcap [COUNT]   write a deterministic corpus of
//!                                    advertising packets (link type 256)
//! ble5_corpus dump IN.pcap           one tab-separated line per packet, in
//!                                    the columns and number formats of the
//!                                    bench/ble5/compare.sh (tshark's fields,
//!                                    numbers in decimal)
//! ble5_corpus json IN.pcap           the message details xng would emit
//!
//! `dump` reads any link type 256 capture, so the same comparison runs on
//! captures from Sniffle, the nRF Sniffer or an SDR sniffer.

use xng_mode_ble5::ll::{self, Phy};
use xng_mode_ble5::pdu::{AuxPtr, ExtPayload, SyncInfo, PDU_TYPE_EXT};
use xng_mode_ble5::{pcap, ExtAdvReport, RawPacket};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 20) % n
    }
    fn coin(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
    fn addr(&mut self) -> [u8; 6] {
        let b = self.bytes(6);
        [b[0], b[1], b[2], b[3], b[4], b[5]]
    }
}

fn generate(count: usize) -> Vec<RawPacket> {
    let mut r = Rng(0xB1E5_C0DE_0000_0001);
    let mut out = Vec::new();
    for n in 0..count {
        let phy = [Phy::Le1M, Phy::Le2M, Phy::CodedS2, Phy::CodedS8][r.below(4) as usize];
        // LE 2M never appears on a primary channel.
        let primary = phy != Phy::Le2M && r.coin(35);
        let channel = if primary {
            37 + r.below(3) as u8
        } else {
            r.below(37) as u8
        };
        let mut e = ExtPayload {
            adv_mode_bits: [0u8, 0, 0, 1, 2][r.below(5) as usize],
            ..Default::default()
        };
        if r.coin(if primary { 20 } else { 75 }) {
            e.adv_a = Some(r.addr());
        }
        if r.coin(15) {
            e.target_a = Some(r.addr());
        }
        if r.coin(8) {
            e.cte_info = Some(r.next() as u8);
        }
        if r.coin(85) {
            e.adi = Some((r.below(16) as u8, r.below(4096) as u16));
        }
        if r.coin(if primary { 95 } else { 30 }) {
            let offset_us = if r.coin(50) {
                r.below(0x2000) as u32 * 30
            } else {
                r.below(0x2000) as u32 * 300
            };
            e.aux_ptr = Some(AuxPtr {
                channel: r.below(37) as u8,
                ca: r.coin(50),
                offset_us,
                phy: r.below(3) as u8,
            });
        }
        if !primary && r.coin(12) {
            let b = r.bytes(5);
            e.sync_info = Some(SyncInfo {
                offset_us: r.below(0x2000) as u32 * if r.coin(50) { 30 } else { 300 }
                    + if r.coin(20) { 2_457_600 } else { 0 },
                interval_us: (6 + r.below(4000) as u32) * 1250,
                channel_map: [b[0], b[1], b[2], b[3], b[4] & 0x1F],
                sca: r.below(8) as u8,
                access_address: r.next() as u32,
                crc_init: r.next() as u32 & 0xFF_FFFF,
                event_counter: r.next() as u16,
            });
        }
        if r.coin(40) {
            e.tx_power = Some(r.below(148) as i8 - 127);
        }
        let hdr_len = e.to_bytes().len() - 1;
        let room = 254usize.saturating_sub(hdr_len);
        if !primary && room > 4 && r.coin(80) {
            // Advertising data: a few well-formed AD structures.
            let mut data = Vec::new();
            while data.len() + 8 < room && r.coin(75) {
                let max = (room - data.len() - 2).min(60);
                let ad: Vec<u8> = match r.below(6) {
                    0 => vec![0x01, 0x06],
                    1 => {
                        // Complete list of 16-bit service UUIDs.
                        let mut v = vec![0x03];
                        let n = 2 * (1 + r.below(3) as usize);
                        v.extend(r.bytes(n));
                        v
                    }
                    2 => {
                        let n = 1 + r.below(max.min(24) as u64) as usize;
                        let mut v = vec![0x09];
                        v.extend((0..n).map(|i| b'a' + (i % 26) as u8));
                        v
                    }
                    3 => vec![0x0A, r.next() as u8],
                    4 => {
                        // Service data: ASTM Remote ID (0xFFFA) or another.
                        let mut v = vec![0x16];
                        v.extend(if r.coin(50) {
                            [0xFA, 0xFF]
                        } else {
                            [0x0F, 0x18]
                        });
                        let n = 1 + r.below((max - 3).max(2) as u64 - 1) as usize;
                        v.extend(r.bytes(n));
                        v
                    }
                    _ => {
                        let mut v = vec![0xFF, 0xFF, 0xFF];
                        let n = r.below((max - 3).max(1) as u64) as usize;
                        v.extend(r.bytes(n));
                        v
                    }
                };
                if data.len() + ad.len() + 1 > room {
                    break;
                }
                data.push(ad.len() as u8);
                data.extend(ad);
            }
            e.adv_data = data;
        }
        let mut pdu = e.to_pdu(r.coin(60), r.coin(30));
        // Channel selection bit, as newer advertisers set it.
        if r.coin(30) {
            pdu[0] |= 0x20;
        }
        debug_assert_eq!(pdu[0] & 0x0F, PDU_TYPE_EXT);
        out.push(RawPacket {
            phy,
            channel,
            access_address: ll::ADV_ACCESS_ADDRESS,
            pdu,
            crc_ok: !r.coin(4),
            rssi_dbfs: -(30.0 + r.below(60) as f32),
            snr_db: 0.0,
            cfo_hz: 0.0,
            fec_corrected: None,
            sample: n as u64 * 40_000,
        });
    }
    out
}

fn dump(packets: &[RawPacket]) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    for (i, p) in packets.iter().enumerate() {
        if writeln!(out, "{}", pcap::summary_row(i + 1, p)).is_err() {
            break;
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("gen") => {
            let count = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(400);
            std::fs::write(&args[2], pcap::write(&generate(count), 4e6)).expect("write pcap");
        }
        Some(cmd @ ("dump" | "json")) => {
            let packets = pcap::read(&std::fs::read(&args[2]).expect("read pcap")).expect("pcap");
            if cmd == "dump" {
                dump(&packets);
            } else {
                for p in packets.into_iter().filter(|p| p.crc_ok) {
                    if let Some(r) = ExtAdvReport::from_packet(p) {
                        println!("{}", r.details());
                    }
                }
            }
        }
        _ => eprintln!("usage: ble5_corpus gen OUT.pcap [COUNT] | dump IN.pcap | json IN.pcap"),
    }
}
