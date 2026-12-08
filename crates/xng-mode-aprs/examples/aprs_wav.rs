//! Bench helper: decode APRS from a PCM16 WAV file (first channel) with the
//! audio demodulator. `--no-repair` turns bit repair off.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .iter()
        .skip(1)
        .find(|a| !a.starts_with("--"))
        .expect("usage: aprs_wav <file.wav> [--no-repair] [--quiet]");
    let quiet = args.iter().any(|a| a == "--quiet");
    let data = std::fs::read(path).unwrap();
    // Minimal RIFF reader: find fmt and data chunks.
    let mut i = 12;
    let (mut ch, mut rate, mut bits) = (1u16, 0u32, 16u16);
    let mut pcm: &[u8] = &[];
    while i + 8 <= data.len() {
        let id = &data[i..i + 4];
        let len = u32::from_le_bytes(data[i + 4..i + 8].try_into().unwrap()) as usize;
        let body = &data[i + 8..(i + 8 + len).min(data.len())];
        if id == b"fmt " {
            ch = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            pcm = body;
        }
        i += 8 + len + (len & 1);
    }
    assert_eq!(bits, 16, "16-bit PCM only");
    let audio: Vec<f32> = pcm
        .chunks_exact(2 * ch as usize)
        .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0)
        .collect();
    let mut d = xng_mode_aprs::afsk::AfskAudioDemod::new(rate as f32);
    d.set_repair(!args.iter().any(|a| a == "--no-repair"));
    let t = std::time::Instant::now();
    let mut n = 0;
    for chunk in audio.chunks(8192) {
        for (raw, repaired) in d.process_marked(chunk) {
            if args.iter().any(|a| a == "--hex") {
                let h: String = raw[..raw.len() - 2]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                println!("{h} {}", if repaired { "R" } else { "C" });
                continue;
            }
            if let Some(f) = xng_mode_aprs::decode_frame(&raw) {
                n += 1;
                if !quiet {
                    let via: Vec<String> = f.ax25.via.iter().map(|a| a.display()).collect();
                    println!(
                        "{}>{}{}{}: {}",
                        f.ax25.source.call(),
                        f.ax25.dest.call(),
                        if via.is_empty() { "" } else { "," },
                        via.join(","),
                        String::from_utf8_lossy(&f.ax25.info)
                    );
                }
            }
        }
    }
    let s = d.stats();
    let secs = audio.len() as f64 / rate as f64;
    let cpu = t.elapsed().as_secs_f64();
    eprintln!("{n} frames ({} clean, {} repaired) in {cpu:.2}s for {secs:.0}s of audio ({:.0}x real time)", s.clean, s.repaired, secs / cpu);
}
