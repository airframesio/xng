//! Bench helper: find ATCS radio frames in FM-discriminator audio (a PCM16
//! WAV, first channel), e.g. the Signal Identification Wiki recordings in
//! xng-corpus `iq/atcs/` converted with
//! `ffmpeg -i ATCSspec200.mp3 -ac 1 -ar 48000 ATCSspec200.wav`.
//! Prints one line per frame: sync errors, polarity, and the 768 frame bits
//! as hex (MSB first). `--count` prints only the number of frames.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .iter()
        .skip(1)
        .find(|a| !a.starts_with("--"))
        .expect("usage: atcs_audio <file.wav> [--count]");
    let data = std::fs::read(path).unwrap();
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
    let mut demod = xng_mode_atcs::demod::AudioDemod::new(rate as f32);
    let mut sync = xng_mode_atcs::FrameSync::new();
    let mut levels = Vec::new();
    demod.process(&audio, &mut levels);
    if args.iter().any(|a| a == "--levels") {
        println!(
            "{}",
            levels
                .iter()
                .map(|b| (b'0' + b) as char)
                .collect::<String>()
        );
        return;
    }
    let frames: Vec<_> = levels.iter().filter_map(|&l| sync.push(l)).collect();
    if args.iter().any(|a| a == "--count") {
        println!("{}", frames.len());
        return;
    }
    for f in &frames {
        let hex: String = f.bytes().iter().map(|b| format!("{b:02x}")).collect();
        println!(
            "sync_errors={} inverted={} {hex}",
            f.sync_errors, f.inverted
        );
    }
    eprintln!("{} frames", frames.len());
}
