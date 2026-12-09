//! Loopback: this crate's modulator into its receiver. This shows the two
//! agree and that synchronization, equalization and decoding hold up
//! under impairments. It does not show agreement with real 802.11
//! transmitters; see the crate documentation.

use num_complex::Complex;
use xng_wifi_ofdm::{coding::crc32, modulate, OfdmReceiver, Rate, RATES};

type C = Complex<f32>;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn uniform(&mut self) -> f32 {
        ((self.next() >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> C {
        let (u, v) = (self.uniform(), self.uniform());
        let r = (-2.0 * u.ln()).sqrt();
        let a = 2.0 * std::f32::consts::PI * v;
        C::new(r * a.cos(), r * a.sin()) * std::f32::consts::FRAC_1_SQRT_2
    }
}

fn psdu(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut p: Vec<u8> = (0..len - 4).map(|_| rng.next() as u8).collect();
    let c = crc32(&p);
    p.extend(c.to_le_bytes());
    p
}

/// Scale, carrier offset, a second path and noise, with silence around.
fn channel(tx: &[C], rng: &mut Rng, snr_db: f32, cfo_hz: f32, echo: Option<(usize, C)>, gain: f32) -> Vec<C> {
    let lead = 300 + (rng.next() % 200) as usize;
    let mut x = vec![C::new(0.0, 0.0); lead];
    x.extend_from_slice(tx);
    x.extend(vec![C::new(0.0, 0.0); 400]);
    if let Some((d, a)) = echo {
        let orig = x.clone();
        for i in d..x.len() {
            x[i] += orig[i - d] * a;
        }
    }
    let w = 2.0 * std::f32::consts::PI * cfo_hz / 20e6;
    let sigma = 10f32.powf(-snr_db / 20.0);
    for (i, v) in x.iter_mut().enumerate() {
        *v = (*v * C::from_polar(gain, w * i as f32 + 0.7)) + rng.gauss() * (sigma * gain);
    }
    x
}

#[test]
fn every_rate_clean() {
    let mut rng = Rng(1);
    for rate in RATES {
        for len in [14, 79, 301] {
            let p = psdu(&mut rng, len);
            let iq = channel(&modulate(&p, rate, 0x5D), &mut rng, 60.0, 0.0, None, 1.0);
            let frames = OfdmReceiver::new().process(&iq);
            assert_eq!(frames.len(), 1, "{} kbit/s len {len}", rate.kbps);
            assert!(frames[0].fcs_ok, "{} kbit/s len {len}", rate.kbps);
            assert_eq!(frames[0].psdu, p);
            assert_eq!(frames[0].rate_kbps, rate.kbps);
        }
    }
}

#[test]
fn every_rate_with_noise_offset_and_multipath() {
    // SNR with a few dB in hand over what each rate needs.
    let snr = [8.0, 11.0, 11.0, 14.0, 17.0, 21.0, 25.0, 27.0];
    let mut rng = Rng(7);
    for (rate, snr) in RATES.iter().zip(snr) {
        let mut ok = 0;
        let trials = 20;
        for t in 0..trials {
            let p = psdu(&mut rng, 120);
            let cfo = [-60e3, -11e3, 0.0, 23e3, 96e3][t % 5];
            let echo = (t % 2 == 1).then(|| (3, C::from_polar(0.35, 1.1)));
            let iq = channel(&modulate(&p, *rate, (t as u8 * 9 + 1) & 0x7F), &mut rng, snr, cfo, echo, 0.05);
            let frames = OfdmReceiver::new().process(&iq);
            if frames.len() == 1 && frames[0].fcs_ok && frames[0].psdu == p {
                ok += 1;
                // The offset comes from one 64-sample correlation, so at
                // 8 dB its standard error is about 2.5 kHz (pilots track
                // what is left). The bound is four of those.
                assert!((frames[0].cfo_hz - cfo).abs() < 10e3, "cfo {} vs {cfo}", frames[0].cfo_hz);
            }
        }
        assert!(ok >= trials * 9 / 10, "{} kbit/s at {snr} dB: {ok}/{trials}", rate.kbps);
    }
}

#[test]
fn stream_in_small_blocks_with_several_frames() {
    let mut rng = Rng(3);
    let mut all = Vec::new();
    let mut sent = Vec::new();
    for i in 0..6 {
        let rate = RATES[(i * 3) % 8];
        let p = psdu(&mut rng, 40 + 37 * i);
        all.extend(channel(&modulate(&p, rate, 0x11 + i as u8), &mut rng, 30.0, 15e3, None, 0.2));
        sent.push(p);
    }
    for block in [97, 1000, 65536] {
        let mut rx = OfdmReceiver::new();
        let mut got = Vec::new();
        for chunk in all.chunks(block) {
            got.extend(rx.process(chunk));
        }
        let got: Vec<Vec<u8>> = got.into_iter().filter(|f| f.fcs_ok).map(|f| f.psdu).collect();
        assert_eq!(got, sent, "block size {block}");
        assert_eq!(rx.stats().fcs_ok, 6);
    }
}

#[test]
fn noise_alone_yields_no_good_frames() {
    let mut rng = Rng(11);
    let iq: Vec<C> = (0..2_000_000).map(|_| rng.gauss() * 0.1).collect();
    let mut rx = OfdmReceiver::new();
    let frames = rx.process(&iq);
    assert!(frames.iter().all(|f| !f.fcs_ok));
    assert!(frames.len() <= 2, "{} false frames", frames.len());
}

#[test]
fn a_nan_remote_id_frame_survives_the_air() {
    // The first NAN Service Discovery Frame of the public sample capture.
    let hex = "d0000000516f9a01000084cca8604324506f9a01017950060409506f9a130327008869199d92090100101d22f0190150004742522d4f502d313233414243440000000000000000000e040001000222";
    let mut p: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
    let c = crc32(&p);
    p.extend(c.to_le_bytes());
    let mut rng = Rng(5);
    let iq = channel(&modulate(&p, Rate::from_kbps(6000).unwrap(), 0x2A), &mut rng, 9.0, -31e3, None, 0.01);
    let frames = OfdmReceiver::new().process(&iq);
    assert_eq!(frames.len(), 1);
    assert!(frames[0].fcs_ok);
    assert_eq!(frames[0].psdu, p);
}
