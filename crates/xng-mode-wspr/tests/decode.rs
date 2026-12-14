//! End-to-end checks on generated signals.

use num_complex::Complex;
use xng_mode_wspr::protocol::{
    pack_type1, symbols, synth, waveform, waveform_along, BAUD, NOMINAL_START_S, PERIOD_S,
};
use xng_mode_wspr::{Aid, Decoder, Options, Session, WsprChannelDecoder};

fn add_noise(x: &mut [f32], sigma: f32, seed: u64) {
    let mut s = seed.max(1);
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 11) as f64 / (1u64 << 53) as f64) as f32
    };
    for v in x {
        let g = (-2.0 * rnd().max(1e-12).ln()).sqrt() * (std::f32::consts::TAU * rnd()).cos();
        *v += sigma * g;
    }
}

/// Amplitude of a tone `snr_db` above noise of deviation `sigma` measured
/// in 2500 Hz, at 12 kHz sampling.
fn amplitude(sigma: f32, snr_db: f64) -> f32 {
    let noise = (sigma * sigma) as f64 * 2500.0 / 6000.0;
    (2.0 * noise * 10f64.powf(snr_db / 10.0)).sqrt() as f32
}

const SIGNALS: [(&str, &str, i32, f64, f64, f64, f64); 4] = [
    // call, grid, dBm, centre Hz, drift Hz, dt s, SNR dB
    ("K1ABC", "FN42", 37, 1432.0, 0.0, 0.0, -18.0),
    ("G4JNT", "IO90", 23, 1478.5, -2.0, 0.6, -24.0),
    ("VK2ZZ", "QF56", 30, 1521.3, 3.0, -0.8, -27.0),
    ("JA1ABC", "PM95", 10, 1580.9, 0.0, 1.9, -22.0),
];

fn period(seed: u64, with: &[usize]) -> Vec<f32> {
    let sigma = 0.05;
    let mut audio = vec![0f32; (PERIOD_S * 12_000.0) as usize];
    for &k in with {
        let (call, grid, dbm, f, drift, dt, snr) = SIGNALS[k];
        let msg = pack_type1(call, grid, dbm).unwrap();
        for (a, s) in
            audio
                .iter_mut()
                .zip(synth(msg, f - 1.5 * BAUD, drift, dt, amplitude(sigma, snr)))
        {
            *a += s;
        }
    }
    add_noise(&mut audio, sigma, seed);
    audio
}

#[test]
fn decodes_generated_signals() {
    let out = Decoder::new(Options::max()).decode_period(
        &period(7, &[0, 1, 2, 3]),
        None,
        &mut Session::new(),
    );
    assert_eq!(
        out.len(),
        4,
        "{:?}",
        out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
    );
    for (call, grid, dbm, f, drift, dt, snr) in SIGNALS {
        let d = out
            .iter()
            .find(|d| d.message.text == format!("{call} {grid} {dbm}"))
            .unwrap_or_else(|| panic!("missing {call}"));
        assert!((d.freq_hz - f).abs() < 0.4, "{call}: {} Hz", d.freq_hz);
        assert!((d.dt_s as f64 - dt).abs() < 0.1, "{call}: dt {}", d.dt_s);
        assert!(
            (d.drift_hz as f64 - drift).abs() < 1.1,
            "{call}: drift {}",
            d.drift_hz
        );
        assert!(
            (d.snr_db as f64 - snr).abs() < 2.5,
            "{call}: snr {}",
            d.snr_db
        );
        assert_eq!(d.aid, Aid::None);
    }
}

/// A message heard once is found again in a later period when it is too
/// weak to decode alone, and is marked as aided.
#[test]
fn history_finds_a_repeat_too_weak_to_decode() {
    let decoder = Decoder::new(Options::max());
    let mut session = Session::new();
    let first = decoder.decode_period(&period(11, &[0]), Some(100), &mut session);
    assert_eq!(first.len(), 1);
    // The same message at -33 dB: below what the code alone can do.
    let sigma = 0.05;
    let mut audio = vec![0f32; (PERIOD_S * 12_000.0) as usize];
    let msg = pack_type1("K1ABC", "FN42", 37).unwrap();
    for (a, s) in audio.iter_mut().zip(synth(
        msg,
        1432.0 - 1.5 * BAUD,
        0.0,
        0.0,
        amplitude(sigma, -33.0),
    )) {
        *a += s;
    }
    add_noise(&mut audio, sigma, 12);
    let alone = decoder.decode_period(&audio, None, &mut Session::new());
    assert!(alone.is_empty());
    let again = decoder.decode_period(&audio, Some(102), &mut session);
    assert_eq!(
        again.len(),
        1,
        "{:?}",
        again.iter().map(|d| &d.message.text).collect::<Vec<_>>()
    );
    assert_eq!(again[0].message.text, "K1ABC FN42 37");
    assert_eq!(again[0].aid, Aid::History);
}

/// Noise alone gives nothing, with or without messages to look for.
#[test]
fn noise_gives_no_decodes() {
    let decoder = Decoder::new(Options::max());
    let mut session = Session::new();
    assert_eq!(
        decoder
            .decode_period(&period(21, &[0, 1, 2, 3]), Some(0), &mut session)
            .len(),
        4
    );
    for seed in 1..=3 {
        let out = decoder.decode_period(&period(100 + seed, &[]), Some(seed as i64), &mut session);
        assert!(
            out.is_empty(),
            "{:?}",
            out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
        );
    }
}

/// The xng channel path: a 48 kHz capture whose centre is 5 kHz below the
/// dial frequency, one period long.
#[test]
fn channel_decoder_finds_signals_in_iq() {
    let (rate, dial_offset) = (48_000.0f64, 5_000.0f64);
    let n = (PERIOD_S * rate) as usize;
    let mut re = vec![0f32; n];
    let mut im = vec![0f32; n];
    add_noise(&mut re, 0.02, 5);
    add_noise(&mut im, 0.02, 6);
    for (call, grid, dbm, f, _, _, _) in &SIGNALS[..2] {
        let sig = waveform(
            &symbols(pack_type1(call, grid, *dbm).unwrap()),
            dial_offset + f - 1.5 * BAUD,
            0.0,
            0.0,
            8192 * 4,
            rate,
        );
        let at = (NOMINAL_START_S * rate) as usize;
        for (k, z) in sig.iter().enumerate() {
            re[at + k] += 0.002 * z.re;
            im[at + k] += 0.002 * z.im;
        }
    }
    let iq: Vec<Complex<f32>> = re
        .iter()
        .zip(&im)
        .map(|(a, b)| Complex::new(*a, *b))
        .collect();
    let mut dec = WsprChannelDecoder::new(rate, dial_offset, false).unwrap();
    dec.undated_replay();
    let mut out = Vec::new();
    for chunk in iq.chunks(16_384) {
        out.extend(dec.process(chunk));
    }
    out.extend(dec.finish());
    let mut texts: Vec<&str> = out.iter().map(|d| d.decode.message.text.as_str()).collect();
    texts.sort();
    assert_eq!(texts, ["G4JNT IO90 23", "K1ABC FN42 37"]);
}

/// A carrier ten times the signal's amplitude sits on one of its tones for
/// forty symbols: the soft bits must discount what is under it.
#[test]
fn decodes_under_a_carrier() {
    let sigma = 0.05;
    let msg = pack_type1("K1ABC", "FN42", 37).unwrap();
    let (f0, amp) = (1450.0 - 1.5 * BAUD, amplitude(sigma, -19.0));
    let mut audio = synth(msg, f0, 0.0, 0.0, amp);
    let symbol = 8192usize;
    let start = (NOMINAL_START_S * 12_000.0) as usize + 60 * symbol;
    for (k, a) in audio[start..start + 40 * symbol].iter_mut().enumerate() {
        let t = k as f64 / 12_000.0;
        *a += 10.0 * amp * (std::f64::consts::TAU * (f0 + 2.0 * BAUD) * t).cos() as f32;
    }
    add_noise(&mut audio, sigma, 11);
    let out = Decoder::new(Options::max()).decode_period(&audio, None, &mut Session::new());
    assert!(
        out.iter().any(|d| d.message.text == "K1ABC FN42 37"),
        "{:?}",
        out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
    );
}

/// A transmitter that holds its frequency and then slides up 3 Hz in the
/// last third: no line or curve fits, the decoder has to follow it.
#[test]
fn follows_a_wandering_frequency() {
    let sigma = 0.05;
    let msg = pack_type1("G4JNT", "IO90", 23).unwrap();
    let track: Vec<f64> = (0..162)
        .map(|i| {
            if i < 108 {
                0.0
            } else {
                3.0 * (i - 108) as f64 / 54.0
            }
        })
        .collect();
    let wave = waveform_along(&symbols(msg), 1520.0 - 1.5 * BAUD, &track, 8192, 12_000.0);
    let mut audio = vec![0f32; (PERIOD_S * 12_000.0) as usize];
    let start = (NOMINAL_START_S * 12_000.0) as usize;
    let amp = amplitude(sigma, -14.0);
    for (a, z) in audio[start..].iter_mut().zip(&wave) {
        *a += amp * z.re;
    }
    add_noise(&mut audio, sigma, 5);
    let out = Decoder::new(Options::max()).decode_period(&audio, None, &mut Session::new());
    assert!(
        out.iter().any(|d| d.message.text == "G4JNT IO90 23"),
        "{:?}",
        out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
    );
}
