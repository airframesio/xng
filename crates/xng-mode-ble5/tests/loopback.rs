//! Modulator → noise, carrier offset, clock error → receiver.

use num_complex::Complex;
use xng_mode_ble5::ll::{self, Phy};
use xng_mode_ble5::modulate;
use xng_mode_ble5::pdu::{AuxPtr, ExtPayload, PduKind};
use xng_mode_ble5::{Ble5ChannelDecoder, Ble5Config, ExtAdvReport};

const RATE: f64 = 4e6;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let u = self.next().max(1e-12);
        let v = self.next();
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

/// Noise of unit-signal SNR `snr_db` in the 4 MHz sampled band, with the
/// signal placed after `lead` samples.
fn channel(sig: &[Complex<f32>], snr_db: f64, lead: usize, seed: u64) -> Vec<Complex<f32>> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed);
    let sigma = (10f64.powf(-snr_db / 10.0) / 2.0).sqrt();
    let n = lead + sig.len() + 4000;
    (0..n)
        .map(|i| {
            let noise = Complex::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
            match i.checked_sub(lead).and_then(|k| sig.get(k)) {
                Some(s) => s + noise,
                None => noise,
            }
        })
        .collect()
}

fn decode(channel_index: u8, x: &[Complex<f32>]) -> Vec<ExtAdvReport> {
    let f = ll::channel_freq_hz(channel_index).unwrap() as f64;
    let mut d = Ble5ChannelDecoder::with_config(RATE, 0.0, f, &Ble5Config::default()).unwrap();
    let mut out = Vec::new();
    // Uneven chunks, as an SDR delivers them.
    for c in x.chunks(16_384 + 37) {
        out.extend(d.process(c));
    }
    out.extend(d.flush());
    out
}

fn payload(sid: u8, did: u16, data_len: usize) -> ExtPayload {
    ExtPayload {
        adv_a: Some([0xC4, 0x5A, 0x10, sid, (did >> 8) as u8, did as u8]),
        adi: Some((sid, did)),
        tx_power: Some(8),
        adv_data: (0..data_len).map(|i| (i * 31 + 7) as u8).collect(),
        ..Default::default()
    }
}

fn run(
    phy: Phy,
    ch: u8,
    e: &ExtPayload,
    snr_db: f64,
    cfo: f64,
    ppm: f64,
    seed: u64,
) -> Vec<ExtAdvReport> {
    let mut sig = modulate::modulate_adv(&e.to_pdu(true, false), phy, ch, RATE);
    if ppm != 0.0 {
        sig = modulate::clock_offset(&sig, ppm);
    }
    modulate::frequency_shift(&mut sig, cfo, RATE);
    decode(
        ch,
        &channel(&sig, snr_db, 5000 + (seed as usize % 7) * 13, seed),
    )
}

#[test]
fn coded_s8_clean() {
    let e = payload(1, 0x101, 40);
    let r = run(Phy::CodedS8, 12, &e, 30.0, 0.0, 0.0, 1);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].packet.phy, Phy::CodedS8);
    assert_eq!(r[0].kind, PduKind::AuxAdvInd);
    assert_eq!(r[0].ext.as_ref(), Some(&e));
    assert_eq!(r[0].packet.fec_corrected, Some(0));
}

#[test]
fn coded_s2_clean() {
    let e = payload(1, 0x102, 60);
    let r = run(Phy::CodedS2, 3, &e, 30.0, 0.0, 0.0, 2);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].packet.phy, Phy::CodedS2);
    assert_eq!(r[0].ext.as_ref(), Some(&e));
}

#[test]
fn le_1m_and_2m_clean() {
    let e = payload(1, 0x103, 30);
    let r = run(Phy::Le1M, 20, &e, 30.0, 0.0, 0.0, 3);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].packet.phy, Phy::Le1M);
    assert_eq!(r[0].ext.as_ref(), Some(&e));
    let e = payload(1, 0x104, 200);
    let r = run(Phy::Le2M, 20, &e, 30.0, 0.0, 0.0, 4);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].packet.phy, Phy::Le2M);
    assert_eq!(r[0].ext.as_ref(), Some(&e));
}

#[test]
fn coded_tolerates_carrier_offset() {
    for (i, cfo) in [-180e3, -150e3, -70e3, 40e3, 110e3, 150e3, 180e3]
        .into_iter()
        .enumerate()
    {
        for phy in [Phy::CodedS8, Phy::CodedS2] {
            let e = payload(2, 0x200 + i as u16, 24);
            let r = run(phy, 37, &e, 20.0, cfo, 0.0, 10 + i as u64);
            assert_eq!(r.len(), 1, "{phy:?} at {cfo} Hz");
            assert_eq!(r[0].ext.as_ref(), Some(&e));
            assert!(
                (r[0].packet.cfo_hz as f64 - cfo).abs() < 8e3,
                "{phy:?} {cfo} measured {}",
                r[0].packet.cfo_hz
            );
        }
    }
}

#[test]
fn uncoded_tolerates_carrier_offset() {
    for (i, cfo) in [-150e3, -60e3, 90e3, 150e3].into_iter().enumerate() {
        for phy in [Phy::Le1M, Phy::Le2M] {
            let e = payload(3, 0x300 + i as u16, 24);
            let r = run(phy, 8, &e, 25.0, cfo, 0.0, 20 + i as u64);
            assert_eq!(r.len(), 1, "{phy:?} at {cfo} Hz");
            assert_eq!(r[0].ext.as_ref(), Some(&e));
        }
    }
}

#[test]
fn longest_coded_packet_with_clock_error() {
    // 255-byte payload at S=8 lasts 33 ms: ±50 ppm at each end slides the
    // symbol timing by several symbols over the packet.
    for (i, ppm) in [-100.0, 100.0].into_iter().enumerate() {
        let e = payload(4, 0x400 + i as u16, 255 - 11);
        let r = run(Phy::CodedS8, 30, &e, 15.0, 30e3, ppm, 30 + i as u64);
        assert_eq!(r.len(), 1, "S=8 at {ppm} ppm");
        assert_eq!(r[0].ext.as_ref(), Some(&e));
        let r = run(Phy::CodedS2, 30, &e, 18.0, -30e3, ppm, 40 + i as u64);
        assert_eq!(r.len(), 1, "S=2 at {ppm} ppm");
        assert_eq!(r[0].ext.as_ref(), Some(&e));
    }
}

/// Packet success over `n` packets at an SNR.
fn success(phy: Phy, snr_db: f64, n: u64) -> f64 {
    let mut ok = 0;
    for k in 0..n {
        let e = payload(5, 0x500 + k as u16, 37);
        let cfo = (k as f64 * 37e3) % 200e3 - 100e3;
        let r = run(phy, 38, &e, snr_db, cfo, 20.0, 100 + k);
        if r.len() == 1 && r[0].ext.as_ref() == Some(&e) {
            ok += 1;
        }
    }
    ok as f64 / n as f64
}

#[test]
fn coded_s8_works_below_the_noise() {
    // SNR is over the whole 4 MHz sampled band: −6 dB there is 0 dB in the
    // 1 MHz the signal occupies.
    let p = success(Phy::CodedS8, -6.0, 20);
    assert!(p >= 0.9, "S=8 at -6 dB: {p}");
}

#[test]
fn coded_s2_weak() {
    let p = success(Phy::CodedS2, 2.0, 20);
    assert!(p >= 0.9, "S=2 at 2 dB: {p}");
}

#[test]
fn noise_alone_decodes_nothing() {
    let x = channel(&[], 0.0, 2_000_000, 77);
    assert!(decode(37, &x).is_empty());
}

#[test]
fn primary_announcement_then_auxiliary_data() {
    // ADV_EXT_IND on 37 pointing at channel 9, then the AUX_ADV_IND there.
    let announce = ExtPayload {
        adi: Some((6, 0x600)),
        aux_ptr: Some(AuxPtr {
            channel: 9,
            ca: true,
            offset_us: 3000,
            phy: 2,
        }),
        ..Default::default()
    };
    let sig = modulate::modulate_adv(&announce.to_pdu(false, false), Phy::CodedS8, 37, RATE);
    let r = decode(37, &channel(&sig, 12.0, 3000, 50));
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].kind, PduKind::AdvExtInd);
    assert!(!r[0].complete);
    assert_eq!(r[0].ext.as_ref().unwrap().aux_ptr.unwrap().channel, 9);

    let data = payload(6, 0x600, 100);
    let r = run(Phy::CodedS8, 9, &data, 12.0, 0.0, 0.0, 51);
    assert_eq!(r[0].kind, PduKind::AuxAdvInd);
    assert!(r[0].complete);
    assert_eq!(r[0].adv_data, data.adv_data);
}

#[test]
fn two_packets_back_to_back() {
    let a = payload(7, 0x700, 10);
    let b = payload(7, 0x701, 12);
    let mut sig = modulate::modulate_adv(&a.to_pdu(true, false), Phy::CodedS8, 37, RATE);
    sig.extend(vec![Complex::new(0.0, 0.0); 600]);
    sig.extend(modulate::modulate_adv(
        &b.to_pdu(true, false),
        Phy::CodedS8,
        37,
        RATE,
    ));
    let r = decode(37, &channel(&sig, 15.0, 4000, 60));
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(r[0].ext.as_ref(), Some(&a));
    assert_eq!(r[1].ext.as_ref(), Some(&b));
}

#[test]
fn packets_come_out_without_a_flush() {
    // A live stream never ends: a packet must be reported once the samples
    // that follow it arrive, not only at the end of a recording.
    let e = payload(8, 0x800, 20);
    let sig = modulate::modulate_adv(&e.to_pdu(true, false), Phy::CodedS8, 37, RATE);
    let x = channel(&sig, 15.0, 6000, 70);
    let f = ll::channel_freq_hz(37).unwrap() as f64;
    let mut d = Ble5ChannelDecoder::with_config(RATE, 0.0, f, &Ble5Config::default()).unwrap();
    let mut out = Vec::new();
    for c in x.chunks(4096) {
        out.extend(d.process(c));
    }
    // More noise, as the stream goes on.
    out.extend(d.process(&channel(&[], 15.0, 8000, 71)));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].ext.as_ref(), Some(&e));
}

#[test]
fn long_range_remote_id_becomes_a_drone_message() {
    use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};
    let prov = || Provenance {
        station: StationIdentity::new("T"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    // An Open Drone ID message pack: one Basic ID (serial number).
    let mut basic = vec![0x02, 0x12];
    basic.extend(b"1596F3LOOPBACK001");
    basic.resize(25, 0);
    let mut ad = vec![0u8, 0x16, 0xFA, 0xFF, 0x0D, 0x2A, 0xF2, 25, 1];
    ad.extend(&basic);
    ad[0] = ad.len() as u8 - 1;
    let e = ExtPayload {
        adv_a: Some([0xE0, 1, 2, 3, 4, 9]),
        adi: Some((9, 0x900)),
        adv_data: ad,
        ..Default::default()
    };
    let r = run(Phy::CodedS8, 22, &e, 3.0, 12e3, 0.0, 80);
    assert_eq!(r.len(), 1);
    assert_eq!(
        r[0].remote_id().map(|(c, m)| (c, m.len())),
        Some((0x2A, 28))
    );
    let m = xng_mode_ble5::to_message(&r[0], chrono::Utc::now(), prov());
    assert_eq!(m.mode, Mode::Ble5);
    assert_eq!(m.frequency_hz, 2_450_000_000);
    assert!(m.decode.crc_ok);
    let MessageBody::Drone {
        protocol, details, ..
    } = &m.body
    else {
        panic!("not a drone message: {:?}", m.body);
    };
    assert_eq!(protocol, "open_drone_id");
    assert_eq!(details["id"], "1596F3LOOPBACK001");
    assert_eq!(details["transport"], "bt_long_range");
    assert_eq!(details["sender"], "e0:01:02:03:04:09");
    assert_eq!(details["link"]["phy"], "LE Coded S=8");
    assert_eq!(details["link"]["channel"], 22);
    assert_eq!(details["link"]["sid"], 9);

    // The same advertiser without Remote ID is a Bluetooth message.
    let plain = payload(9, 0x901, 12);
    let r = run(Phy::CodedS8, 22, &plain, 10.0, 0.0, 0.0, 81);
    let m = xng_mode_ble5::to_message(&r[0], chrono::Utc::now(), prov());
    let MessageBody::Bluetooth { kind, details } = &m.body else {
        panic!("not a Bluetooth message");
    };
    assert_eq!(kind, "aux_adv_ind");
    assert_eq!(details["long_range"], true);
    assert_eq!(
        details["address"].as_str().map(str::to_ascii_lowercase),
        Some("c4:5a:10:09:09:01".into())
    );
}
