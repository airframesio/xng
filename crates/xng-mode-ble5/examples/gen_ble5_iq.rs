//! Write a synthetic 2.4 GHz capture (cf32) with Bluetooth 5 traffic on
//! several LE channels: a long-range Remote ID advertiser (ADV_EXT_IND on
//! channel 37, AUX_ADV_IND with an Open Drone ID message pack on channel 3),
//! a chained advertisement on LE Coded S=2 and LE 2M, and an LE 1M
//! extended advertiser. Use it to try the mode without a radio:
//!
//! cargo run --release -p xng-mode-ble5 --example gen_ble5_iq -- /tmp/ble5.cf32
//! xng decode /tmp/ble5.cf32 -m ble5 -r 12000000 -c 2406M
//!
//! The capture is 12 MS/s centred on 2406 MHz (channels 37, 0, 1, 2, 3).

use num_complex::Complex;
use std::io::Write;
use xng_mode_ble5::ll::{self, Phy};
use xng_mode_ble5::modulate;
use xng_mode_ble5::pdu::{AuxPtr, ExtPayload};

const RATE: f64 = 12e6;
const CENTER: f64 = 2_406e6;

/// One 25-byte Open Drone ID message from its type nibble and body.
fn odid(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![(kind << 4) | 2];
    m.extend(body);
    m.resize(25, 0);
    m
}

/// A message pack with a Basic ID (serial number) and a Location.
fn remote_id_pack(lat: f64, lon: f64) -> Vec<u8> {
    let mut basic = vec![0x12];
    basic.extend(b"1596F3XNGTEST0001");
    let mut loc = vec![0x20, 45, 12, 0];
    loc.extend(((lat * 1e7) as i32).to_le_bytes());
    loc.extend(((lon * 1e7) as i32).to_le_bytes());
    // Pressure altitude, geodetic altitude and height: (m + 1000) / 0.5.
    for alt in [120.0f64, 135.0, 60.0] {
        loc.extend((((alt + 1000.0) / 0.5) as u16).to_le_bytes());
    }
    let msgs = [odid(0, &basic), odid(1, &loc)];
    let mut pack = vec![0xF2, 25, msgs.len() as u8];
    for m in &msgs {
        pack.extend(m);
    }
    pack
}

fn service_data(counter: u8, pack: &[u8]) -> Vec<u8> {
    let mut ad = vec![(4 + pack.len()) as u8 + 1, 0x16, 0xFA, 0xFF, 0x0D, counter];
    ad.extend(pack);
    ad
}

struct Mixer {
    out: Vec<Complex<f32>>,
}

impl Mixer {
    /// Add a packet on `channel` starting at `at_s` seconds with `gain`.
    fn add(&mut self, pdu: &[u8], phy: Phy, channel: u8, at_s: f64, gain: f32, cfo: f64) {
        let mut sig = modulate::modulate_adv(pdu, phy, channel, RATE);
        let off = ll::channel_freq_hz(channel).unwrap() as f64 - CENTER + cfo;
        modulate::frequency_shift(&mut sig, off, RATE);
        let start = (at_s * RATE) as usize;
        for (i, s) in sig.iter().enumerate() {
            if let Some(o) = self.out.get_mut(start + i) {
                *o += s * gain;
            }
        }
    }
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "ble5.cf32".into());
    let seconds = 0.6;
    let mut m = Mixer {
        out: vec![Complex::new(0.0, 0.0); (seconds * RATE) as usize],
    };
    let drone = Some([0xE4, 0x7A, 0x2C, 0x10, 0x20, 0x30]);

    // Three Remote ID advertising events, the aircraft moving north.
    for ev in 0..3u8 {
        let t = 0.02 + ev as f64 * 0.18;
        let announce = ExtPayload {
            adi: Some((1, 0x100 + ev as u16)),
            aux_ptr: Some(AuxPtr {
                channel: 3,
                ca: true,
                offset_us: 6000,
                phy: 2,
            }),
            tx_power: Some(8),
            ..Default::default()
        };
        m.add(
            &announce.to_pdu(false, false),
            Phy::CodedS8,
            37,
            t,
            0.05,
            23e3,
        );
        let data = ExtPayload {
            adv_a: drone,
            adi: Some((1, 0x100 + ev as u16)),
            adv_data: service_data(ev, &remote_id_pack(38.5816 + ev as f64 * 2e-4, -121.4944)),
            ..Default::default()
        };
        m.add(
            &data.to_pdu(true, false),
            Phy::CodedS8,
            3,
            t + 0.006,
            0.05,
            23e3,
        );
    }

    // A 400-byte advertisement in two PDUs: S=2 on channel 1, then LE 2M on
    // channel 2.
    let name = b"xng chained advertising test";
    let mut big = vec![name.len() as u8 + 1, 0x09];
    big.extend(name);
    big.extend([0xFF, 0xFF, 0xFF, 0xFF]);
    big.extend((0..249u8).map(|i| i ^ 0x5A));
    let (a, b) = big.split_at(200);
    let first = ExtPayload {
        adv_a: Some([0xC0, 0xFF, 0xEE, 0x00, 0x00, 0x01]),
        adi: Some((2, 0x222)),
        aux_ptr: Some(AuxPtr {
            channel: 2,
            ca: false,
            offset_us: 9000,
            phy: 1,
        }),
        adv_data: a.to_vec(),
        ..Default::default()
    };
    m.add(
        &first.to_pdu(true, false),
        Phy::CodedS2,
        1,
        0.10,
        0.2,
        -40e3,
    );
    let rest = ExtPayload {
        adi: Some((2, 0x222)),
        adv_data: b.to_vec(),
        ..Default::default()
    };
    m.add(&rest.to_pdu(false, false), Phy::Le2M, 2, 0.109, 0.2, -40e3);

    // An LE 1M extended advertiser: announcement on 37, data on channel 0.
    let ann = ExtPayload {
        adi: Some((0, 0x042)),
        aux_ptr: Some(AuxPtr {
            channel: 0,
            ca: false,
            offset_us: 1500,
            phy: 0,
        }),
        ..Default::default()
    };
    m.add(&ann.to_pdu(false, false), Phy::Le1M, 37, 0.30, 0.2, 10e3);
    let adv = ExtPayload {
        adv_a: Some([0x5C, 0x11, 0x22, 0x33, 0x44, 0x55]),
        adi: Some((0, 0x042)),
        adv_data: vec![
            0x02, 0x01, 0x06, 0x09, 0x09, b'x', b'n', b'g', b'-', b't', b'e', b's', b't',
        ],
        ..Default::default()
    };
    m.add(&adv.to_pdu(true, false), Phy::Le1M, 0, 0.3015, 0.2, 10e3);

    // Receiver noise, 26 dB under the strongest packets.
    let mut s = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut f = std::io::BufWriter::new(std::fs::File::create(&path).expect("create output"));
    for v in &m.out {
        let (u, w) = (rnd().max(1e-12), rnd());
        let r = (-2.0 * u.ln()).sqrt() * 0.007;
        let n = Complex::new(
            (r * (6.283_185_307 * w).cos()) as f32,
            (r * (6.283_185_307 * w).sin()) as f32,
        );
        let x = v + n;
        f.write_all(&x.re.to_le_bytes()).unwrap();
        f.write_all(&x.im.to_le_bytes()).unwrap();
    }
    eprintln!(
        "wrote {path}: {seconds} s at {RATE} S/s centred on {} MHz",
        CENTER / 1e6
    );
}
