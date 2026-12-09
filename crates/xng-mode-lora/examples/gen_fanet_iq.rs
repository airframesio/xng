//! Write a synthetic capture (cf32, little endian) with FANET traffic, for
//! trying the decoder and the dashboard without a radio: a paraglider and
//! a UAV circling, a pilot who has landed, a weather station and a name.
//!
//!   cargo run -p xng-mode-lora --release --example gen_fanet_iq -- fanet.cf32
//!   xng decode fanet.cf32 -m fanet -r 1000000 -c 868.2M --channels 868.2
//!
//! Pass `us` as a second argument for the 500 kHz zone (then decode with
//! `-c 920.8M --channels 920.8`).

use num_complex::Complex;
use std::io::Write;
use xng_mode_lora::coding::CodingParams;
use xng_mode_lora::fanet::{self, FrameBuilder};
use xng_mode_lora::modulate::{modulate, TxParams};

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn g(&mut self) -> f64 {
        (-2.0 * self.f().max(1e-12).ln()).sqrt() * (2.0 * std::f64::consts::PI * self.f()).cos()
    }
}

/// The frames of the scene, in transmit order.
pub fn scene() -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let name = |m: u8, id: u16, n: &str| FrameBuilder::new(2, m, id).payload(n.as_bytes()).build();
    frames.push(name(0x11, 0x03CE, "Mara"));
    frames.push(name(0x07, 0x2A10, "Survey UAV 2"));
    frames.push(name(0x01, 0x010B, "Niesen Kulm"));
    // Weather station: gateway, 12.5 C, wind 240 deg 18 km/h gusting 31,
    // 64 %, 1017.3 hPa, battery 87 %.
    let mut wx = vec![0x80 | 0x40 | 0x20 | 0x10 | 0x08 | 0x02];
    wx.extend(fanet::encode_absolute_position(46.6449, 7.6514));
    wx.extend([25, 171, 90, 0x80 | 31, 160]);
    wx.extend(5873u16.to_le_bytes());
    wx.push(13);
    frames.push(FrameBuilder::new(4, 0x01, 0x010B).payload(&wx).build());
    for step in 0..12 {
        let a = step as f64 * 0.5;
        // Paraglider thermalling over Interlaken.
        let p = fanet::tracking_payload(
            46.700 + 0.004 * a.cos(),
            7.860 + 0.006 * a.sin(),
            1650 + step * 22,
            1,
            true,
            34.0,
            2.1,
            (a.to_degrees() + 90.0) % 360.0,
        );
        frames.push(FrameBuilder::new(1, 0x11, 0x03CE).payload(&p).build());
        // UAV flying a survey line.
        let p = fanet::tracking_payload(46.660 + 0.0015 * step as f64, 7.780 + 0.004 * step as f64, 820, 7, false, 52.0, 0.0, 61.0);
        frames.push(FrameBuilder::new(1, 0x07, 0x2A10).payload(&p).build());
    }
    // A hang glider further east, and a pilot on the ground who landed well.
    let p = fanet::tracking_payload(46.722, 7.935, 2380, 2, true, 58.0, -1.4, 250.0);
    frames.push(FrameBuilder::new(1, 0x08, 0x0456).payload(&p).build());
    let mut g = fanet::encode_absolute_position(46.6842, 7.8425).to_vec();
    g.push(0x91);
    frames.push(FrameBuilder::new(7, 0x20, 0x0101).payload(&g).build());
    frames.push(name(0x20, 0x0101, "Anna"));
    let mut msg = vec![0u8];
    msg.extend(b"Landed at Lehn, all good");
    frames.push(FrameBuilder::new(3, 0x20, 0x0101).payload(&msg).build());
    frames
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| "fanet.cf32".into());
    let us = args.get(2).map(String::as_str) == Some("us");
    let (bw, os) = if us { (500e3, 2) } else { (250e3, 4) };
    let mut rng = Rng(0x00FA_4E70);
    let sigma = 0.05f32;
    let mut noise = |n: usize, x: &mut Vec<Complex<f32>>| {
        for _ in 0..n {
            x.push(Complex::new(sigma * rng.g() as f32, sigma * rng.g() as f32));
        }
    };
    let mut x = Vec::new();
    noise(20_000, &mut x);
    for (i, f) in scene().iter().enumerate() {
        let tx = TxParams {
            coding: CodingParams { sf: 7, cr: 1 + (i % 4) as u8, ldro: false },
            bw_hz: bw,
            preamble: 12,
            sync_word: fanet::SYNC_WORD,
        };
        let err = ((i % 5) as f64 - 2.0) * 1800.0;
        let sig = modulate(f, &tx, os, err, err / 868.2e6 * 1e6);
        let at = x.len();
        noise(sig.len(), &mut x);
        for (a, s) in x[at..].iter_mut().zip(&sig) {
            *a += *s * 0.5;
        }
        noise(30_000, &mut x);
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(&path).expect("create output"));
    for s in &x {
        out.write_all(&s.re.to_le_bytes()).unwrap();
        out.write_all(&s.im.to_le_bytes()).unwrap();
    }
    eprintln!("wrote {} samples at 1 MS/s to {path} ({})", x.len(), if us { "500 kHz zone" } else { "250 kHz zone" });
}
