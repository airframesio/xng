//! Wideband decode speed under a busy band: synthetic ring-alert bursts at
//! random offsets (default 600 bursts/s, what a good L-band antenna hears in
//! 2.5 MHz) plus noise, fed in 65536-sample reads like an Airspy.
//!
//! cargo run --release -p xng-mode-iridium --example wideband_load -- [rate] [seconds] [bursts_per_s]
use num_complex::Complex;
use std::time::Instant;
use std::hash::{Hash, Hasher};
use xng_mode_iridium::{decode_bits, frame, modulate, wideband::IridiumWideband};

fn push_field(bits: &mut Vec<u8>, v: u32, n: usize) {
    for k in (0..n).rev() {
        bits.push(((v >> k) & 1) as u8);
    }
}

fn ira_bits(sat: u32) -> Vec<u8> {
    let mut d = Vec::new();
    push_field(&mut d, sat, 7);
    push_field(&mut d, 5, 6);
    for v in [100i32, -200, 1500] {
        let sign = if v < 0 { 1 } else { 0 };
        let mag = if v < 0 { v + (1 << 11) } else { v } as u32;
        push_field(&mut d, sign, 1);
        push_field(&mut d, mag, 11);
    }
    push_field(&mut d, 9, 7);
    push_field(&mut d, 0, 1);
    push_field(&mut d, 0, 1);
    push_field(&mut d, 3, 5);
    d.extend(std::iter::repeat_n(1, 42));
    while d.len() % 21 != 0 {
        d.push(0);
    }
    let mut nblk = d.len() / 21;
    while (nblk - 3) % 2 != 0 {
        d.extend(std::iter::repeat_n(0, 21));
        nblk += 1;
    }
    let blocks: Vec<Vec<u8>> =
        d.chunks_exact(21).map(|x| frame::bch_encode(frame::RINGALERT_BCH_POLY, x)).collect();
    let mut bits: Vec<u8> = frame::ACCESS_DL.to_vec();
    bits.extend(frame::interleave3(&blocks[0], &blocks[1], &blocks[2]));
    for pair in blocks[3..].chunks_exact(2) {
        bits.extend(frame::interleave2(&pair[0], &pair[1]));
    }
    bits
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let fs: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(2_500_000.0);
    let secs: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(4.0);
    let rate: f64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(600.0);
    let n = (fs * secs) as usize;
    let mut sig = vec![Complex::new(0.0f32, 0.0); n];
    let mut rng = 0x1234_5678_9abc_def1u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng as f64 / u64::MAX as f64
    };
    let bursts = (rate * secs) as usize;
    // Bursts sit on the ~41.7 kHz channel grid, as on the air.
    let chans = (fs * 0.9 / 41_667.0) as i64;
    let mut placed = 0;
    for _ in 0..bursts {
        let ch = (next() * chans as f64) as i64 - chans / 2;
        let off = ch as f64 * 41_667.0 + (next() - 0.5) * 8_000.0;
        let burst = modulate::modulate(&ira_bits((next() * 100.0) as u32), 64, fs, off, 0.3);
        let at = (next() * (n - burst.len()) as f64) as usize;
        for (i, s) in burst.iter().enumerate() {
            sig[at + i] += s;
        }
        placed += 1;
    }
    for s in &mut sig {
        *s += Complex::new((next() as f32 - 0.5) * 0.02, (next() as f32 - 0.5) * 0.02);
    }
    let mut wb = IridiumWideband::new(fs).unwrap();
    let t = Instant::now();
    let (mut demods, mut frames) = (0, 0);
    // Hash of every demodulated bit stream: an optimization must leave it unchanged.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for chunk in sig.chunks(65_536) {
        for b in wb.process(chunk) {
            demods += 1;
            b.bits.hash(&mut h);
            b.offset_hz.to_bits().hash(&mut h);
            if decode_bits(&b.bits).is_some() {
                frames += 1;
            }
        }
    }
    let el = t.elapsed().as_secs_f64();
    println!(
        "{fs} S/s, {secs} s, {placed} bursts: {demods} demods, {frames} frames, hash {:016x}, {el:.2} s = {:.2}x realtime",
        h.finish(),
        secs / el
    );
}
