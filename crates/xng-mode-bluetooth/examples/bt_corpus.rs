//! Corpus tool: decode Bluetooth from IQ recordings or capture files to
//! JSON lines, optionally writing a Wireshark-readable pcap, so xng can be
//! compared packet for packet with reference decoders (see
//! `bench/bluetooth/`).
//!
//! ```text
//! bt_corpus iq <file> --rate 4e6 --channel 37 [--format cs8] [--offset HZ]
//!                     [--pcap out.pcap] [--no-repair]
//! bt_corpus iq <file> --rate 4e6 --classic [--freq HZ] [--raw]
//! bt_corpus pcap <file>
//! bt_corpus synth <out-prefix> [--snr DB] [--repeat N] [--seed N]
//! bt_corpus sweep [--packets N] [--dump-dir DIR]
//! ```
//! `synth` writes a deterministic 4 MS/s test corpus (`<prefix>_ble37.cs8`,
//! `<prefix>_classic.cs8`, `<prefix>_truth.jsonl`); `sweep` measures packet
//! success against signal-to-noise ratio and prints one JSON line per
//! point. SNR here is signal power over the noise power in 1 MHz (Es/N0).
//! Output lines: `{"t": seconds, "crc_ok": …, "pdu": hex, …details}`; a
//! summary goes to stderr.

use num_complex::Complex;
use std::collections::BTreeSet;
use xng_mode_bluetooth::ble::demod::air_bits;
use xng_mode_bluetooth::ble::{build_adv_pdu, PduType};
use xng_mode_bluetooth::classic::demod::ClassicDemod;
use xng_mode_bluetooth::classic::{self, decode_packet, encode_packet, id_packet, Fhs, Header, Payload, GIAC_LAP};
use xng_mode_bluetooth::gfsk::{modulate, testing::{add_noise, noise, shift, Rng}};
use xng_mode_bluetooth::ClassicChannelDecoder;
use xng_mode_bluetooth::ble::ad::describe;
use xng_mode_bluetooth::pcap::{ble_phdr_record, read_ble, PcapWriter, LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR};
use xng_mode_bluetooth::{read_iq, BleChannelDecoder};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

const RATE: f64 = 4e6;
const SPS: usize = 4;
const AMP: f32 = 0.25;

/// Noise power per sample at 4 MS/s for a given Es/N0 in dB.
fn noise_power(snr_db: f64) -> f32 {
    (AMP as f64 * AMP as f64 / 10f64.powf(snr_db / 10.0) * SPS as f64) as f32
}

fn to_cs8(iq: &[Complex<f32>]) -> Vec<u8> {
    iq.iter()
        .flat_map(|x| [x.re, x.im])
        .map(|v| (v * 127.0).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect()
}

/// The BLE advertising PDUs of the synthetic corpus: one of each kind of
/// thing a scan sees, including the drone-relevant ones.
fn ble_corpus_pdus() -> Vec<(&'static str, Vec<u8>)> {
    let mut v = Vec::new();
    let adv = |t: PduType, random: bool, addr: [u8; 6], data: &[u8]| build_adv_pdu(t, random, &addr, data);
    let mut ibeacon = vec![0x02, 0x01, 0x06, 0x1A, 0xFF, 0x4C, 0x00, 0x02, 0x15];
    ibeacon.extend((0x10u8..0x20).collect::<Vec<_>>());
    ibeacon.extend([0x00, 0x01, 0x00, 0x02, 0xC5]);
    v.push(("ibeacon", adv(PduType::AdvNonconnInd, true, [0xD5, 0x01, 0x02, 0x03, 0x04, 0x05], &ibeacon)));
    let mut dji = vec![0x02, 0x01, 0x06, 0x0A, 0x09];
    dji.extend(b"DJI-RC-N1");
    dji.extend([0x05, 0xFF, 0xAA, 0x08, 0x01, 0x02]);
    v.push(("dji_controller", adv(PduType::AdvInd, false, [0x60, 0x60, 0x1F, 0x12, 0x34, 0x56], &dji)));
    // ASTM F3411 Basic ID: type 0 / version 2, serial number, multirotor.
    let mut rid = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, 0x01, 0x02, 0x12];
    rid.extend(b"1581F5FKD229N00A1B2C");
    rid.extend([0, 0, 0]);
    v.push(("remote_id_basic", adv(PduType::AdvNonconnInd, true, [0xC9, 0x11, 0x22, 0x33, 0x44, 0x55], &rid)));
    let mut loc = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, 0x02, 0x12, 0x22];
    loc.extend([0x5A, 0x14, 0x00, 0x80, 0x1D, 0x0B, 0x17, 0x40, 0x9A, 0x2E, 0xB7, 0x34, 0x08, 0x40, 0x08, 0x10, 0x08, 0x2A, 0x0B, 0x10, 0x27, 0x01, 0x00]);
    v.push(("remote_id_location", adv(PduType::AdvNonconnInd, true, [0xC9, 0x11, 0x22, 0x33, 0x44, 0x55], &loc)));
    let eddy = [0x02, 0x01, 0x06, 0x03, 0x03, 0xAA, 0xFE, 0x0E, 0x16, 0xAA, 0xFE, 0x10, 0xEE, 0x03, b'a', b'i', b'r', b'f', b'r', b'a', b'm', 0x07];
    v.push(("eddystone_url", adv(PduType::AdvNonconnInd, true, [0xE1, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE], &eddy)));
    let mut tile = vec![0x02, 0x01, 0x06, 0x03, 0x03, 0xED, 0xFE, 0x05, 0x09];
    tile.extend(b"Tile");
    v.push(("tile_tracker", adv(PduType::AdvInd, true, [0xF0, 0x0D, 0x00, 0x00, 0x00, 0x01], &tile)));
    let mut ms = vec![0x1E, 0xFF, 0x06, 0x00, 0x01, 0x09, 0x20, 0x02];
    ms.extend([0x5Au8; 23]);
    v.push(("microsoft_cdp", adv(PduType::AdvNonconnInd, true, [0x2A, 0x10, 0x20, 0x30, 0x40, 0x50], &ms)));
    let mut findmy = vec![0x1E, 0xFF, 0x4C, 0x00, 0x12, 0x19, 0x10];
    findmy.extend((0u8..24).map(|i| i.wrapping_mul(11)).collect::<Vec<_>>());
    v.push(("apple_find_my", adv(PduType::AdvNonconnInd, true, [0xDB, 0x77, 0x66, 0x55, 0x44, 0x33], &findmy)));
    let mut scan_req = vec![0x03 | 0x40, 12];
    scan_req.extend([0x01, 0x02, 0x03, 0x04, 0x05, 0x46]);
    scan_req.extend([0x56, 0x34, 0x12, 0x1F, 0x60, 0x60]);
    v.push(("scan_req", scan_req));
    let mut rsp = vec![0x0B, 0x09];
    rsp.extend(b"Anafi-G123");
    rsp.extend([0x02, 0x0A, 0x04]);
    v.push(("scan_rsp_drone_name", adv(PduType::ScanRsp, false, [0x90, 0x3A, 0xE6, 0x01, 0x02, 0x03], &rsp)));
    let mut conn = vec![0x05 | 0x40, 34];
    conn.extend([0x01, 0x02, 0x03, 0x04, 0x05, 0x46]);
    conn.extend([0x56, 0x34, 0x12, 0x1F, 0x60, 0x60]);
    conn.extend([0x78, 0x56, 0x34, 0xAF, 0xAB, 0xCD, 0xEF, 0x02, 0x07, 0x00, 0x18, 0x00, 0x00, 0x00, 0x48, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x1F, 0xA9]);
    v.push(("connect_ind", conn));
    let mut direct = vec![0x01 | 0x40 | 0x80, 12];
    direct.extend([0x05, 0x04, 0x03, 0x02, 0x01, 0xC2]);
    direct.extend([0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x4F]);
    v.push(("adv_direct_ind", direct));
    v.push(("adv_ext_ind", vec![0x07, 0x07, 0x06, 0x18, 0x34, 0x12, 0x25, 0x60, 0x01]));
    let mut en = vec![0x03, 0x03, 0x6F, 0xFD, 0x17, 0x16, 0x6F, 0xFD];
    en.extend((0u8..20).map(|i| i.wrapping_mul(7).wrapping_add(3)).collect::<Vec<_>>());
    v.push(("exposure_notification", adv(PduType::AdvNonconnInd, true, [0x1C, 0x9A, 0x8B, 0x7C, 0x6D, 0x5E], &en)));
    let fast_pair = [0x02, 0x01, 0x06, 0x06, 0x16, 0x2C, 0xFE, 0x00, 0x01, 0xF0, 0x02, 0x0A, 0xF4];
    v.push(("fast_pair", adv(PduType::AdvInd, true, [0x7A, 0x00, 0x11, 0x22, 0x33, 0x44], &fast_pair)));
    let mut hr = vec![0x02, 0x01, 0x06, 0x03, 0x19, 0x41, 0x03, 0x03, 0x03, 0x0D, 0x18, 0x11, 0x07];
    hr.extend((0u8..16).collect::<Vec<_>>());
    v.push(("heart_rate_sensor", adv(PduType::AdvInd, true, [0xEE, 0x00, 0x00, 0x00, 0x00, 0x02], &hr)));
    v
}

/// Classic test traffic: three piconets, an inquiry scan and two
/// inquiry responses (one from a drone maker's OUI, with a name).
fn classic_corpus() -> Vec<(String, u32, Option<u8>, Vec<u8>)> {
    let mut v = Vec::new();
    let h = |t: u8, lt: u8, seq: bool| Header { lt_addr: lt, packet_type: t, flow: true, arqn: false, seqn: seq };
    for (p, (lap, uap)) in [(0x5F2A1Cu32, 0x4Eu8), (0xC0FFEE, 0xA7), (0x001F2A, 0x60)].into_iter().enumerate() {
        for i in 0..6u8 {
            let clk6 = (i * 11 + p as u8 * 5) & 0x3F;
            let data: Vec<u8> = (0..(5 + 3 * i)).map(|x| x.wrapping_mul(17).wrapping_add(i)).collect();
            let (name, t, payload) = match i {
                0 => ("NULL", 0, Payload::None),
                1 => ("POLL", 1, Payload::None),
                2 | 4 => ("DM1", 3, Payload::Acl { llid: 2, data: data[..data.len().min(17)].to_vec() }),
                3 => ("DH1", 4, Payload::Acl { llid: 1, data }),
                _ => ("DM3", 10, Payload::Acl { llid: 2, data: (0..60u8).collect() }),
            };
            v.push((name.to_string(), lap, Some(uap), encode_packet(lap, uap, clk6, h(t, 1 + (i % 3), i & 1 == 1), &payload)));
        }
    }
    for _ in 0..4 {
        v.push(("ID".to_string(), GIAC_LAP, None, id_packet(GIAC_LAP)));
    }
    let fhs = |lap: u32, uap: u8, nap: u16, eir: bool| Fhs {
        lap,
        uap,
        nap,
        eir,
        sr: 1,
        class_of_device: 0x5A_020C,
        lt_addr: 0,
        clk27_2: 0x0ABC_DEF,
        page_scan_mode: 0,
    };
    v.push(("FHS".to_string(), GIAC_LAP, Some(0), encode_packet(GIAC_LAP, 0, 0x13, h(2, 0, false), &Payload::Fhs(fhs(0x1F2A3B, 0x1F, 0x6060, true)))));
    let mut eir = vec![0x09, 0x09];
    eir.extend(b"Mavic RC");
    eir.extend([0x02, 0x0A, 0x04]);
    v.push(("EIR".to_string(), GIAC_LAP, Some(0), encode_packet(GIAC_LAP, 0, 0x15, h(3, 0, false), &Payload::Acl { llid: 2, data: eir })));
    v.push(("FHS".to_string(), GIAC_LAP, Some(0), encode_packet(GIAC_LAP, 0, 0x2A, h(2, 0, false), &Payload::Fhs(fhs(0x334455, 0x22, 0x0011, false)))));
    v
}

/// Lay bursts out in a recording with noise, random carrier offsets and
/// modulation indexes inside the allowed range.
fn lay_out(bursts: &[Vec<u8>], h_range: (f64, f64), cfo_max: f64, snr_db: f64, rng: &mut Rng) -> Vec<Complex<f32>> {
    let np = noise_power(snr_db);
    let mut iq = noise(6000, np, rng);
    for bits in bursts {
        let h = h_range.0 + (h_range.1 - h_range.0) * rng.uniform() as f64;
        let cfo = (rng.uniform() as f64 * 2.0 - 1.0) * cfo_max;
        let mut burst = modulate(bits, SPS, h, AMP);
        shift(&mut burst, cfo, RATE);
        add_noise(&mut burst, np, rng);
        iq.extend(burst);
        let gap = 5000 + (rng.next_u64() % 600) as usize;
        iq.extend(noise(gap, np, rng));
    }
    iq
}

fn synth(args: &[String], prefix: &str) -> Result<(), String> {
    let snr: f64 = arg(args, "--snr").unwrap_or("30".into()).parse().map_err(|e| format!("--snr: {e}"))?;
    let repeat: usize = arg(args, "--repeat").unwrap_or("3".into()).parse().map_err(|e| format!("--repeat: {e}"))?;
    let seed: u64 = arg(args, "--seed").unwrap_or("1".into()).parse().map_err(|e| format!("--seed: {e}"))?;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed);
    let mut truth = String::new();
    let pdus = ble_corpus_pdus();
    let mut bursts = Vec::new();
    for _ in 0..repeat {
        for (name, pdu) in &pdus {
            bursts.push(air_bits(37, pdu));
            truth.push_str(&format!("{{\"radio\":\"ble\",\"name\":\"{name}\",\"pdu\":\"{}\"}}\n", hex(pdu)));
        }
    }
    let ble = lay_out(&bursts, (0.45, 0.55), 100_000.0, snr, &mut rng);
    let mut bursts = Vec::new();
    for _ in 0..repeat {
        for (name, lap, uap, bits) in classic_corpus() {
            bursts.push(bits);
            let uap = uap.map_or("null".to_string(), |u| format!("\"{u:02X}\""));
            truth.push_str(&format!("{{\"radio\":\"classic\",\"type\":\"{name}\",\"lap\":\"{lap:06X}\",\"uap\":{uap}}}\n"));
        }
    }
    let cl = lay_out(&bursts, (0.28, 0.35), 60_000.0, snr, &mut rng);
    let w = |name: String, data: Vec<u8>| std::fs::write(&name, data).map_err(|e| format!("{name}: {e}"));
    w(format!("{prefix}_ble37.cs8"), to_cs8(&ble))?;
    w(format!("{prefix}_classic.cs8"), to_cs8(&cl))?;
    w(format!("{prefix}_truth.jsonl"), truth.into_bytes())?;
    eprintln!(
        "{prefix}: {} BLE packets in {:.2} s, {} Classic packets in {:.2} s, Es/N0 {snr} dB",
        pdus.len() * repeat,
        ble.len() as f64 / RATE,
        classic_corpus().len() * repeat,
        cl.len() as f64 / RATE
    );
    Ok(())
}

/// Packet success against Es/N0, one JSON line per point.
fn sweep(args: &[String]) -> Result<(), String> {
    let packets: usize = arg(args, "--packets").unwrap_or("300".into()).parse().map_err(|e| format!("--packets: {e}"))?;
    let dump = arg(args, "--dump-dir");
    let pdus = ble_corpus_pdus();
    for snr in [6.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 22.0] {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ (snr as u64 * 7919));
        // BLE: packets recovered with a good CRC, with and without repair.
        let sent: Vec<Vec<u8>> = (0..packets).map(|i| pdus[i % pdus.len()].1.clone()).collect();
        let bursts: Vec<Vec<u8>> = sent.iter().map(|p| air_bits(37, p)).collect();
        let iq = lay_out(&bursts, (0.45, 0.55), 100_000.0, snr, &mut rng);
        let iq8 = read_iq(&to_cs8(&iq), "cs8")?;
        let count = |repair: bool| -> Result<(usize, usize), String> {
            let mut dec = BleChannelDecoder::for_channel(RATE, 0.0, 37)?;
            dec.set_repair(repair);
            let mut frames = Vec::new();
            for c in iq8.chunks(65_536) {
                frames.extend(dec.process(c));
            }
            frames.extend(dec.flush());
            // Score in order: every decoded PDU must be one that was sent.
            let mut it = sent.iter();
            let mut good = 0;
            let mut wrong = 0;
            for f in &frames {
                if it.any(|p| *p == f.report.pdu) { good += 1 } else { wrong += 1 }
            }
            Ok((good, wrong))
        };
        let (ble_plain, _) = count(false)?;
        let (ble_repair, ble_wrong) = count(true)?;

        // Classic: access codes found for the right LAP, and payload CRCs.
        let lap = 0x5F2A1C;
        let h = Header { lt_addr: 1, packet_type: 3, flow: true, arqn: false, seqn: false };
        let bursts: Vec<Vec<u8>> = (0..packets)
            .map(|i| {
                let data: Vec<u8> = (0..12u8).map(|x| x.wrapping_mul(29).wrapping_add(i as u8)).collect();
                encode_packet(lap, 0x4E, (i % 64) as u8, h, &Payload::Acl { llid: 2, data })
            })
            .collect();
        let iq = lay_out(&bursts, (0.28, 0.35), 60_000.0, snr, &mut rng);
        let bytes = to_cs8(&iq);
        let iq8 = read_iq(&bytes, "cs8")?;
        let mut d = ClassicDemod::new(SPS);
        let mut raw = Vec::new();
        for c in iq8.chunks(65_536) {
            raw.extend(d.process(c));
        }
        raw.extend(d.flush());
        let ac = raw.iter().filter(|r| r.lap == lap).count();
        let false_ac = raw.len() - ac;
        let crc = raw.iter().filter(|r| r.lap == lap && decode_packet(&r.bits, Some(0x4E)).first().is_some_and(|d| d.crc_ok)).count();
        if let Some(dir) = &dump {
            let name = format!("{dir}/classic_snr{snr:02.0}.cs8");
            std::fs::write(&name, &bytes).map_err(|e| format!("{name}: {e}"))?;
        }
        println!(
            "{{\"es_n0_db\":{snr},\"packets\":{packets},\"ble_crc_ok\":{ble_plain},\"ble_crc_ok_with_repair\":{ble_repair},\"ble_wrong\":{ble_wrong},\"classic_ac\":{ac},\"classic_false_ac\":{false_ac},\"classic_payload_crc\":{crc}}}"
        );
    }
    Ok(())
}

fn classic_iq(args: &[String], file: &str) -> Result<(), String> {
    let rate: f64 = arg(args, "--rate").ok_or("--rate is required")?.parse().map_err(|e| format!("--rate: {e}"))?;
    let offset: f64 = arg(args, "--offset").unwrap_or("0".into()).parse().map_err(|e| format!("--offset: {e}"))?;
    let freq: u64 = arg(args, "--freq").unwrap_or("2426000000".into()).parse().map_err(|e| format!("--freq: {e}"))?;
    let format = arg(args, "--format").unwrap_or("cs8".into());
    let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let iq = read_iq(&bytes, &format)?;
    if args.iter().any(|a| a == "--raw") {
        // Every access code, unconfirmed: for detection-rate scoring.
        if (rate - RATE).abs() > 1.0 || offset != 0.0 {
            return Err("--raw needs a 4 MS/s recording centred on the channel".into());
        }
        let mut d = ClassicDemod::new(SPS);
        let mut raw = Vec::new();
        for c in iq.chunks(65_536) {
            raw.extend(d.process(c));
        }
        raw.extend(d.flush());
        for r in &raw {
            let best = decode_packet(&r.bits, None).into_iter().next().filter(|d| d.crc_ok);
            println!(
                "{{\"t\":{:.6},\"lap\":\"{:06X}\",\"ac_errors\":{},\"has_header\":{},\"uap\":{},\"type\":{}}}",
                r.sample_index as f64 / RATE,
                r.lap,
                r.ac_errors,
                r.has_header(),
                best.as_ref().map_or("null".into(), |d| format!("\"{:02X}\"", d.uap)),
                best.as_ref().map_or("null".into(), |d| format!("\"{}\"", classic::packet_type_name(d.header.packet_type))),
            );
        }
        eprintln!("{file}: {} access codes", raw.len());
        return Ok(());
    }
    let mut dec = ClassicChannelDecoder::new(rate, offset, freq)?;
    dec.set_report_interval(0.05);
    let mut n = 0;
    let mut out = Vec::new();
    for c in iq.chunks(65_536) {
        out.extend(dec.process(c));
    }
    out.extend(dec.flush());
    for s in &out {
        let mut j = s.details.clone();
        j["kind"] = s.kind.into();
        j["t"] = (s.sample_index as f64 / dec.channel_rate()).into();
        j["verified"] = s.verified.into();
        j["rssi_db"] = s.rssi_dbfs.into();
        println!("{j}");
        n += 1;
    }
    eprintln!("{file}: {} access codes, {n} sightings", dec.frames_seen);
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: bt_corpus iq <file> --rate HZ --channel N [--format cs8|cu8|cs16|cf32|txt] [--offset HZ] [--pcap OUT] [--no-repair]\n       bt_corpus iq <file> --rate HZ --classic [--freq HZ] [--raw]\n       bt_corpus pcap <file>\n       bt_corpus synth <out-prefix> [--snr DB] [--repeat N] [--seed N]\n       bt_corpus sweep [--packets N] [--dump-dir DIR]";
    if args.first().map(String::as_str) == Some("sweep") {
        return sweep(&args);
    }
    let (cmd, file) = match (args.first(), args.get(1)) {
        (Some(c), Some(f)) => (c.as_str(), f.as_str()),
        _ => return Err(usage.into()),
    };
    if cmd == "synth" {
        return synth(&args, file);
    }
    if cmd == "iq" && args.iter().any(|a| a == "--classic") {
        return classic_iq(&args, file);
    }
    let mut addrs = BTreeSet::new();
    let mut n = 0usize;
    match cmd {
        "pcap" => {
            for (ts, r) in read_ble(file).map_err(|e| format!("{file}: {e}"))? {
                let mut j = describe(&r);
                j["t"] = ts.into();
                j["crc_ok"] = r.crc_ok.into();
                j["pdu"] = hex(&r.pdu).into();
                if let Some(v) = r.rssi_db {
                    j["rssi_db"] = v.into();
                }
                if r.crc_ok {
                    if let Some(a) = j.get("address").and_then(|a| a.as_str()) {
                        addrs.insert(a.to_string());
                    }
                }
                n += 1;
                println!("{j}");
            }
            eprintln!("{file}: {n} advertising packets, {} addresses", addrs.len());
        }
        "iq" => {
            let rate: f64 = arg(&args, "--rate").ok_or(usage)?.parse().map_err(|e| format!("--rate: {e}"))?;
            let channel: u8 = arg(&args, "--channel").unwrap_or("37".into()).parse().map_err(|e| format!("--channel: {e}"))?;
            let offset: f64 = arg(&args, "--offset").unwrap_or("0".into()).parse().map_err(|e| format!("--offset: {e}"))?;
            let format = arg(&args, "--format").unwrap_or_else(|| {
                if file.ends_with(".txt") { "txt".into() } else if file.ends_with(".cf32") || file.ends_with(".cfile") { "cf32".into() } else { "cs8".into() }
            });
            let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let iq = read_iq(&bytes, &format)?;
            let mut dec = BleChannelDecoder::for_channel(rate, offset, channel)?;
            if args.iter().any(|a| a == "--no-repair") {
                dec.set_repair(false);
            }
            let mut pcap = match arg(&args, "--pcap") {
                Some(p) => {
                    let f = std::fs::File::create(&p).map_err(|e| format!("{p}: {e}"))?;
                    Some(PcapWriter::new(std::io::BufWriter::new(f), LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR).map_err(|e| e.to_string())?)
                }
                None => None,
            };
            let ch_rate = dec.channel_rate();
            let mut frames = Vec::new();
            for chunk in iq.chunks(65_536) {
                frames.extend(dec.process(chunk));
            }
            frames.extend(dec.flush());
            let mut repaired = 0;
            for f in &frames {
                let t = f.sample_index as f64 / ch_rate;
                let mut j = describe(&f.report);
                j["t"] = t.into();
                j["crc_ok"] = true.into();
                j["pdu"] = hex(&f.report.pdu).into();
                j["rssi_db"] = f.report.rssi_db.unwrap_or(0.0).into();
                j["freq_offset_hz"] = f.freq_offset_hz.into();
                if let Some(s) = f.snr_db {
                    j["snr_db"] = s.into();
                }
                if f.repaired_bits > 0 {
                    j["repaired_bits"] = f.repaired_bits.into();
                    repaired += 1;
                }
                if let Some(a) = j.get("address").and_then(|a| a.as_str()) {
                    addrs.insert(a.to_string());
                }
                println!("{j}");
                if let Some(w) = &mut pcap {
                    w.write_raw(t, &ble_phdr_record(&f.report)).map_err(|e| e.to_string())?;
                }
            }
            eprintln!(
                "{file}: {:.3} s of IQ, {} sync hits, {} CRC-good packets ({repaired} repaired), {} addresses",
                iq.len() as f64 / rate,
                dec.frames_seen,
                frames.len(),
                addrs.len()
            );
        }
        _ => return Err(usage.into()),
    }
    Ok(())
}
