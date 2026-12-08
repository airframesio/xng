//! Corpus tool: decode Bluetooth from IQ recordings or capture files to
//! JSON lines, optionally writing a Wireshark-readable pcap, so xng can be
//! compared packet for packet with reference decoders (see
//! `bench/bluetooth/`).
//!
//! ```text
//! bt_corpus iq <file> --rate 4e6 --channel 37 [--format cs8] [--offset HZ]
//!                     [--pcap out.pcap] [--no-repair]
//! bt_corpus pcap <file>
//! ```
//! Output lines: `{"t": seconds, "crc_ok": …, "pdu": hex, …details}`; a
//! summary goes to stderr.

use std::collections::BTreeSet;
use xng_mode_bluetooth::ble::ad::describe;
use xng_mode_bluetooth::pcap::{ble_phdr_record, read_ble, PcapWriter, LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR};
use xng_mode_bluetooth::{read_iq, BleChannelDecoder};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: bt_corpus iq <file> --rate HZ --channel N [--format cs8|cu8|cs16|cf32|txt] [--offset HZ] [--pcap OUT] [--no-repair]\n       bt_corpus pcap <file>";
    let (cmd, file) = match (args.first(), args.get(1)) {
        (Some(c), Some(f)) => (c.as_str(), f.as_str()),
        _ => return Err(usage.into()),
    };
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
