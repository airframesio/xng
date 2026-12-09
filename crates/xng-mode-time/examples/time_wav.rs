//! Decode a time-signal IQ WAV (16-bit stereo I/Q, e.g. a KiwiSDR
//! `kiwirecorder -m iq` capture tuned to the carrier).
//!
//! `cargo run -p xng-mode-time --example time_wav -- FILE.wav CARRIER_HZ [START_UTC] [LAT,LON]`
//!
//! START_UTC (RFC 3339) is the wall time of the first sample; with it the
//! clock check runs. LAT,LON is the receiver, for the propagation delay.

use num_complex::Complex;
use std::time::{Duration, UNIX_EPOCH};
use xng_mode_time::TimeChannelDecoder;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: time_wav FILE.wav CARRIER_HZ [START_UTC] [LAT,LON]");
        std::process::exit(2);
    }
    let data = std::fs::read(&args[1]).expect("read wav");
    let carrier: u64 = args[2].parse().expect("carrier Hz");
    let (rate, samples) = read_wav_iq(&data).expect("16-bit stereo PCM WAV");
    // KiwiSDR writes its ~12 kHz IQ rate rounded down (11999): treat it as
    // the channel rate.
    let rate = if (rate - xng_mode_time::CHANNEL_RATE).abs() < 20.0 {
        xng_mode_time::CHANNEL_RATE
    } else {
        rate
    };
    let mut dec = TimeChannelDecoder::new(rate, 0.0)
        .expect("decoder")
        .with_carrier(carrier);
    if let Some(s) = args.get(3).filter(|s| !s.is_empty()) {
        let t = chrono::DateTime::parse_from_rfc3339(s).expect("start UTC");
        dec.set_stream_start(UNIX_EPOCH + Duration::from_millis(t.timestamp_millis() as u64));
    }
    if let Some(p) = args.get(4) {
        let (a, b) = p.split_once(',').expect("LAT,LON");
        dec.set_receiver_position(a.parse().unwrap(), b.parse().unwrap());
    }
    let block = (rate / 10.0) as usize;
    let mut n = 0;
    for chunk in samples.chunks(block) {
        for f in dec.process(chunk) {
            n += 1;
            let m = xng_mode_time::to_message(
                &f,
                carrier,
                dec.level_dbfs(),
                xng_types::Provenance {
                    station: xng_types::StationIdentity::new("wav"),
                    app: xng_types::AppInfo::xng(),
                    sdr: None,
                    channel: None,
                },
            );
            if let xng_types::MessageBody::Time { details, .. } = m.body {
                println!("{}", details);
            }
        }
    }
    eprintln!("{n} frames; keying SNR {:?} dB", dec.snr_db());
}

fn read_wav_iq(d: &[u8]) -> Option<(f64, Vec<Complex<f32>>)> {
    if &d[0..4] != b"RIFF" || &d[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12;
    let mut rate = 0u32;
    let mut out = Vec::new();
    while i + 8 <= d.len() {
        let id = &d[i..i + 4];
        let n = u32::from_le_bytes(d[i + 4..i + 8].try_into().ok()?) as usize;
        let body = &d[i + 8..(i + 8 + n).min(d.len())];
        if id == b"fmt " {
            let ch = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes(body[4..8].try_into().ok()?);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            if ch != 2 || bits != 16 {
                return None;
            }
        } else if id == b"data" {
            for s in body.chunks_exact(4) {
                let re = i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0;
                let im = i16::from_le_bytes([s[2], s[3]]) as f32 / 32768.0;
                out.push(Complex::new(re, im));
            }
        }
        i += 8 + n + (n & 1);
    }
    (rate > 0).then_some((rate as f64, out))
}
