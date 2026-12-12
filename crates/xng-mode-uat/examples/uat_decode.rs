//! Decode a 978 MHz capture at 2.083334 MS/s and print one dump978-style raw
//! line per frame: `-<payload hex>;rs=N;` (downlink) or `+<payload hex>;rs=N;`
//! (uplink), the corrected payload without parity. With `--json` the decoded
//! message follows as a second line.
//!
//! Usage: uat_decode FILE [--format cu8|cs8|cs16|cf32] [--rate HZ] [--json]

use num_complex::Complex;
use std::io::Read;
use xng_mode_uat::{UatChannelDecoder, UatMessage, CHANNEL_RATE};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args
        .first()
        .expect("usage: uat_decode FILE [--format F] [--rate HZ] [--json]");
    let mut format = "cu8".to_string();
    let mut rate = CHANNEL_RATE;
    let mut json = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                format = args[i + 1].clone();
                i += 1;
            }
            "--rate" => {
                rate = args[i + 1].parse().expect("rate");
                i += 1;
            }
            "--json" => json = true,
            other => panic!("unknown option {other}"),
        }
        i += 1;
    }
    let mut dec = UatChannelDecoder::new(rate).expect("decoder");
    let mut file = std::fs::File::open(path).expect("open");
    let bytes_per = match format.as_str() {
        "cu8" | "cs8" => 2,
        "cs16" => 4,
        "cf32" => 8,
        f => panic!("unknown format {f}"),
    };
    let mut buf = vec![0u8; bytes_per * 262_144];
    let mut iq: Vec<Complex<f32>> = Vec::with_capacity(262_144);
    loop {
        let mut got = 0;
        while got < buf.len() {
            match file.read(&mut buf[got..]).expect("read") {
                0 => break,
                n => got += n,
            }
        }
        if got < bytes_per {
            break;
        }
        iq.clear();
        for c in buf[..got].chunks_exact(bytes_per) {
            iq.push(match format.as_str() {
                "cu8" => Complex::new((c[0] as f32 - 127.5) / 127.5, (c[1] as f32 - 127.5) / 127.5),
                "cs8" => Complex::new(c[0] as i8 as f32 / 127.0, c[1] as i8 as f32 / 127.0),
                "cs16" => Complex::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                ),
                _ => Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                ),
            });
        }
        for f in dec.process(&iq) {
            let sign = if matches!(f.message, UatMessage::Downlink(_)) {
                '-'
            } else {
                '+'
            };
            let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
            println!("{sign}{hex};rs={};", f.errors);
            if json {
                println!("{}", f.details());
            }
        }
    }
}
