//! Decode EOT/HOT packets from a receiver-audio WAV file (FM discriminator
//! output, e.g. a scanner recording or PyEOT's `demo3eot.wav`).
//!
//! `cargo run --release -p xng-mode-eot --example eot_wav -- FILE.wav [--json]`
//!
//! Prints one line per packet and a final `packets: N` count. With `--json`,
//! one object per line: `{"t", "corrected", "bits", "frame"}` for an EOT
//! packet (`bits` the 74 packet bits after any repair, then the trailer
//! bit, which no check covers, when the lanes could read it; `t` the time
//! in seconds into the file at the end of the 256-sample chunk in which it
//! was reported, so up to 256 samples plus two bits after the packet
//! ends), and
//! `{"t", "hot"}` for a HOT command. That is enough to line the output up
//! with another decoder's.

use xng_mode_eot::EotAudioDecoder;

/// Minimal RIFF/WAVE reader: PCM 8/16/24/32-bit or IEEE float, first channel.
fn read_wav(d: &[u8]) -> Result<(f64, Vec<f32>), String> {
    if d.len() < 12 || &d[0..4] != b"RIFF" || &d[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let (mut fmt, mut data) = (None, None);
    let mut p = 12;
    while p + 8 <= d.len() {
        let id = &d[p..p + 4];
        let len = u32::from_le_bytes(d[p + 4..p + 8].try_into().unwrap()) as usize;
        let body = &d[p + 8..(p + 8 + len).min(d.len())];
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        p += 8 + len + (len & 1);
    }
    let fmt = fmt.ok_or("no fmt chunk")?;
    let data = data.ok_or("no data chunk")?;
    let tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let ch = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap()) as f64;
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]) as usize;
    let bps = bits / 8;
    let frame = bps * ch;
    let float = tag == 3 || (tag == 0xFFFE && fmt.len() >= 26 && fmt[24] == 3);
    let samples = data
        .chunks_exact(frame)
        .map(|f| match (bps, float) {
            (1, _) => (f[0] as f32 - 128.0) / 128.0,
            (2, _) => i16::from_le_bytes([f[0], f[1]]) as f32 / 32768.0,
            (3, _) => (i32::from_le_bytes([0, f[0], f[1], f[2]]) >> 8) as f32 / 8_388_608.0,
            (4, true) => f32::from_le_bytes([f[0], f[1], f[2], f[3]]),
            (4, false) => i32::from_le_bytes([f[0], f[1], f[2], f[3]]) as f32 / 2_147_483_648.0,
            _ => 0.0,
        })
        .collect();
    Ok((rate, samples))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .expect("usage: eot_wav FILE.wav [--json]");
    let json = args.iter().any(|a| a == "--json");
    let (rate, audio) = read_wav(&std::fs::read(path).expect("read")).expect("wav");
    let mut dec = EotAudioDecoder::new(rate);
    let mut n = 0;
    let mut pos = 0;
    let print = |t: f64, f: &xng_mode_eot::EotDecodedFrame| {
        if json {
            let bits: String = f.packet_bits.iter().map(|&b| char::from(b'0' + b)).collect();
            let line = serde_json::json!({"t": t, "corrected": f.corrected, "bits": bits, "frame": f.frame});
            println!("{line}");
        } else {
            let fr = &f.frame;
            println!(
                "unit {} pressure {} psig motion {} marker {} turbine {} battery {} charge used {} type {} bch {} fixed {}",
                fr.unit_addr,
                fr.pressure_psi,
                fr.motion,
                fr.marker_light,
                fr.turbine,
                fr.battery_condition_text,
                fr.battery_charge_used,
                fr.message_type,
                fr.bch_ok,
                f.corrected
            );
        }
    };
    // Short chunks, so that `t` is close to the packet's end.
    for chunk in audio.chunks(256) {
        pos += chunk.len();
        let t = pos as f64 / rate;
        for f in dec.process(chunk) {
            n += 1;
            print(t, &f);
        }
        for c in dec.take_commands() {
            n += 1;
            if json {
                println!("{}", serde_json::json!({"t": t, "hot": c}));
            } else {
                println!(
                    "HOT command {} (0x{:02X}) to unit {} copies_ok {} fixed {}",
                    c.command_text, c.command, c.unit_addr, c.copies_ok, c.corrected
                );
            }
        }
    }
    // Packets still held for the trailer vote when the file ended.
    for f in dec.finish() {
        n += 1;
        print(pos as f64 / rate, &f);
    }
    println!("packets: {n}");
}
