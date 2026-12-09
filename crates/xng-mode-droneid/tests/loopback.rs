//! Modulate → channel → decode loopback for the OcuSync burst path.

use num_complex::Complex;
use xng_mode_droneid::frame::{FlightInfoBuilder, Record};
use xng_mode_droneid::modulate::modulate_burst;
use xng_mode_droneid::ofdm::SAMPLE_RATE;
use xng_mode_droneid::{Burst, DroneIdDecoder};

type C32 = Complex<f32>;

struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    /// Complex Gaussian with unit total power.
    fn gauss(&mut self) -> C32 {
        let r = (-self.uniform().ln()).sqrt();
        let t = 2.0 * std::f32::consts::PI * self.uniform();
        C32::new(r * t.cos(), r * t.sin())
    }
}

struct Channel {
    snr_db: f32,
    cfo_hz: f64,
    /// Second path: (delay in samples, relative amplitude).
    echo: Option<(usize, f32)>,
    lead: usize,
    seed: u64,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            snr_db: 30.0,
            cfo_hz: 0.0,
            echo: None,
            lead: 20_000,
            seed: 1,
        }
    }
}

/// Bursts spaced out in noise, at 15.36 MS/s.
fn capture(bursts: &[Vec<C32>], ch: &Channel) -> Vec<C32> {
    let mut rng = Rng(0x9E3779B97F4A7C15 ^ ch.seed);
    let gap = 30_000;
    let total = ch.lead + bursts.iter().map(|b| b.len() + gap).sum::<usize>() + 30_000;
    let mut clean = vec![C32::new(0.0, 0.0); total];
    let mut at = ch.lead;
    for b in bursts {
        for (i, v) in b.iter().enumerate() {
            clean[at + i] += *v;
            if let Some((d, a)) = ch.echo {
                clean[at + i + d] += *v * C32::from_polar(a, 1.1);
            }
        }
        at += b.len() + gap;
    }
    let sigma = 10f32.powf(-ch.snr_db / 20.0);
    clean
        .iter()
        .enumerate()
        .map(|(n, v)| {
            let ph = 2.0 * std::f64::consts::PI * ch.cfo_hz * n as f64 / SAMPLE_RATE + 0.7;
            v * C32::new(ph.cos() as f32, ph.sin() as f32) * 0.05 + rng.gauss() * sigma * 0.05
        })
        .collect()
}

fn decode(iq: &[C32], rate: f64, offset: f64) -> Vec<Burst> {
    let mut dec = DroneIdDecoder::new(rate, offset).unwrap();
    let mut out = Vec::new();
    // Uneven chunks exercise the streaming boundaries.
    for chunk in iq.chunks(6_001) {
        out.extend(dec.process(chunk));
    }
    out.extend(dec.flush());
    out
}

fn frame(seq: u16) -> Vec<u8> {
    let mut b = FlightInfoBuilder::default();
    b.info.sequence = seq;
    b.frame()
}

fn assert_seq(b: &Burst, seq: u16) {
    let Some(Record::FlightInfo(f)) = &b.record else {
        panic!("burst did not decode: {b:?}")
    };
    assert_eq!(f.sequence, seq);
    assert_eq!(f.serial, "XNGTEST0000001");
}

#[test]
fn clean_nine_and_eight_symbol_bursts() {
    let bursts = vec![
        modulate_burst(&frame(10), true),
        modulate_burst(&frame(11), false),
        modulate_burst(&frame(12), true),
    ];
    let got = decode(&capture(&bursts, &Channel::default()), SAMPLE_RATE, 0.0);
    assert_eq!(got.len(), 3, "{got:?}");
    for (b, seq) in got.iter().zip([10, 11, 12]) {
        assert_seq(b, seq);
        assert_eq!(b.corrected_bits, 0);
        assert!(b.snr_db > 20.0, "snr {}", b.snr_db);
        assert!((b.rssi_dbfs + 26.0).abs() < 2.0, "rssi {}", b.rssi_dbfs);
    }
    assert_eq!(got[0].frame, frame(10));
}

#[test]
fn carrier_offsets_up_to_several_carriers() {
    for cfo in [
        -71_000.0, -20_500.0, -7_400.0, 3_000.0, 7_600.0, 15_000.0, 33_300.0, 64_000.0,
    ] {
        let ch = Channel {
            cfo_hz: cfo,
            snr_db: 15.0,
            ..Default::default()
        };
        let got = decode(
            &capture(&[modulate_burst(&frame(3), true)], &ch),
            SAMPLE_RATE,
            0.0,
        );
        assert_eq!(got.len(), 1, "cfo {cfo}");
        assert_seq(&got[0], 3);
        assert!(
            (got[0].cfo_hz as f64 - cfo).abs() < 300.0,
            "cfo {cfo} estimated {}",
            got[0].cfo_hz
        );
    }
}

#[test]
fn low_snr() {
    // QPSK at an overall rate near 1/5: bursts well under 0 dB still decode.
    let mut ok = 0;
    let trials = 20;
    for seed in 0..trials {
        let ch = Channel {
            snr_db: -1.0,
            cfo_hz: 4_100.0,
            seed,
            ..Default::default()
        };
        let got = decode(
            &capture(&[modulate_burst(&frame(7), true)], &ch),
            SAMPLE_RATE,
            0.0,
        );
        ok += got.iter().filter(|b| b.decoded()).count();
    }
    assert!(
        ok >= trials as usize - 1,
        "decoded {ok} of {trials} at -1 dB"
    );
}

/// Prints the decode rate against SNR; run with `--ignored --nocapture`.
#[test]
#[ignore]
fn sensitivity_curve() {
    for snr in [-6.0, -5.0, -4.0, -3.0, -2.0, -1.0, 0.0, 2.0] {
        let trials = 40;
        let mut ok = 0;
        let mut seen = 0;
        for seed in 0..trials {
            let ch = Channel {
                snr_db: snr,
                cfo_hz: 4_100.0,
                seed: seed + 100,
                ..Default::default()
            };
            let got = decode(
                &capture(&[modulate_burst(&frame(7), seed % 2 == 0)], &ch),
                SAMPLE_RATE,
                0.0,
            );
            ok += got.iter().filter(|b| b.decoded()).count();
            seen += got.len();
        }
        println!("snr {snr:+.0} dB: decoded {ok}/{trials}, reported {seen}");
    }
}

#[test]
fn multipath_echo() {
    let ch = Channel {
        echo: Some((23, 0.6)),
        snr_db: 12.0,
        cfo_hz: -9_000.0,
        ..Default::default()
    };
    let got = decode(
        &capture(
            &[
                modulate_burst(&frame(5), true),
                modulate_burst(&frame(6), false),
            ],
            &ch,
        ),
        SAMPLE_RATE,
        0.0,
    );
    assert_eq!(got.len(), 2);
    assert_seq(&got[0], 5);
    assert_seq(&got[1], 6);
}

/// Resample a 15.36 MS/s capture to `rate` and shift it up by `offset`.
fn retune(iq: &[C32], rate: f64, offset: f64) -> Vec<C32> {
    let n = (iq.len() as f64 * rate / SAMPLE_RATE) as usize - 8;
    (0..n)
        .map(|m| {
            // Windowed-sinc interpolation, 16 taps.
            let t = m as f64 * SAMPLE_RATE / rate;
            let i0 = t.floor() as isize;
            let mut acc = C32::new(0.0, 0.0);
            for k in -7..=8 {
                let i = i0 + k;
                if i < 0 || i as usize >= iq.len() {
                    continue;
                }
                let x = t - i as f64;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let w = 0.5 + 0.5 * (std::f64::consts::PI * x / 8.0).cos();
                acc += iq[i as usize] * (sinc * w) as f32;
            }
            let ph = 2.0 * std::f64::consts::PI * offset * m as f64 / rate;
            acc * C32::new(ph.cos() as f32, ph.sin() as f32)
        })
        .collect()
}

#[test]
fn other_capture_rates_and_offsets() {
    let ch = Channel {
        snr_db: 18.0,
        cfo_hz: 2_000.0,
        ..Default::default()
    };
    let base = capture(
        &[
            modulate_burst(&frame(21), true),
            modulate_burst(&frame(22), true),
        ],
        &ch,
    );
    for (rate, offset) in [
        (20_000_000.0, 0.0),
        (30_720_000.0, 5_000_000.0),
        (50_000_000.0, -15_000_000.0),
        (12_000_000.0, 0.0),
        (10_000_000.0, 0.0),
        (15_360_000.0, 1_500_000.0),
    ] {
        let got = decode(&retune(&base, rate, offset), rate, offset);
        assert_eq!(got.len(), 2, "rate {rate} offset {offset}: {got:?}");
        assert_seq(&got[0], 21);
        assert_seq(&got[1], 22);
    }
}

#[test]
fn noise_and_unrelated_signals_give_nothing() {
    let mut rng = Rng(42);
    // Noise with a strong tone and a burst of wideband noise in it.
    let iq: Vec<C32> = (0..400_000)
        .map(|n| {
            let tone = C32::from_polar(0.3, 0.01 * n as f32);
            let loud = if (100_000..110_000).contains(&n) {
                20.0
            } else {
                1.0
            };
            rng.gauss() * 0.01 * loud + tone
        })
        .collect();
    assert!(decode(&iq, SAMPLE_RATE, 0.0).is_empty());
}

#[test]
fn corrupted_burst_is_a_sighting_not_a_record() {
    // Blank two data symbols of a strong burst: sync is fine, data is not.
    let mut b = modulate_burst(&frame(9), true);
    for v in b[1_200..3_200].iter_mut() {
        *v = C32::new(0.0, 0.0);
    }
    let mut rng = Rng(7);
    for v in b[6_600..9_800].iter_mut() {
        *v = rng.gauss();
    }
    let got = decode(&capture(&[b], &Channel::default()), SAMPLE_RATE, 0.0);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(!got[0].decoded() && !got[0].block_ok);
}

#[test]
fn rejects_unusable_captures() {
    assert!(DroneIdDecoder::new(2_400_000.0, 0.0).is_err());
    assert!(DroneIdDecoder::new(20_000_000.0, 8_000_000.0).is_err());
    assert!(DroneIdDecoder::new(20_000_000.0, 2_000_000.0).is_ok());
}
