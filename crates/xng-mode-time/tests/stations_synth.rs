//! Synthetic end-to-end tests for every keyed station: encode known minutes
//! with the published code layouts, key a carrier (or AM ticks) with them,
//! start the capture mid-second, add noise, and check the decoder returns
//! the right UTC, a validity gate, reception quality and a clock check.

use chrono::{DateTime, Duration as CDuration, Utc};
use num_complex::Complex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use xng_mode_time::keyed::{self, Layout};
use xng_mode_time::{
    modulate, stations, FrameKind, TimeChannelDecoder, TimeDecoder, TimeFrame, CHANNEL_RATE,
};

struct Lcg(u64);
impl Lcg {
    fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = (self.0 >> 16) as u32;
        ((x as f64 + 1.0) / (u32::MAX as f64 + 2.0)) as f32
    }
}

fn add_awgn(iq: &mut [Complex<f32>], sigma: f32, seed: u64) {
    let mut rng = Lcg(seed);
    for s in iq.iter_mut() {
        let u1 = rng.next_f32().max(1e-9);
        let u2 = rng.next_f32();
        let mag = sigma * (-2.0 * u1.ln()).sqrt();
        *s += Complex::new(
            mag * (std::f32::consts::TAU * u2).cos(),
            mag * (std::f32::consts::TAU * u2).sin(),
        );
    }
}

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn sys(t: DateTime<Utc>) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(t.timestamp_millis() as u64)
}

/// Feed `iq` in 0.1 s blocks.
fn run(dec: &mut TimeChannelDecoder, iq: &[Complex<f32>]) -> Vec<TimeFrame> {
    let mut out = Vec::new();
    for blk in iq.chunks(1_200) {
        out.extend(dec.process(blk));
    }
    out
}

const LEAD: f64 = 0.437;

/// Codes for `n` consecutive minutes starting at the minute `first`.
fn minutes(n: i64, first: DateTime<Utc>, enc: impl Fn(DateTime<Utc>) -> [u8; 60]) -> Vec<u8> {
    (0..n)
        .flat_map(|k| enc(first + CDuration::minutes(k)))
        .collect()
}

/// Run a carrier-keyed station and return the frames, with the wall time of
/// the first sample set so the clock check runs.
fn keyed_run(
    layout: &Layout,
    codes: &[u8],
    carrier: u64,
    first_sec: DateTime<Utc>,
    sigma: f32,
    seed: u64,
) -> Vec<TimeFrame> {
    let mut iq = modulate::keyed_carrier_iq(layout, codes, LEAD, CHANNEL_RATE, 3.0, 0.5);
    add_awgn(&mut iq, sigma, seed);
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(carrier);
    dec.set_stream_start(sys(first_sec) - Duration::from_secs_f64(LEAD));
    run(&mut dec, &iq)
}

fn check_clock(f: &TimeFrame) {
    let c = f.clock.expect("clock check");
    assert!(
        c.offset_ms.abs() < 2.0,
        "{} clock offset {} ms",
        f.station,
        c.offset_ms
    );
}

#[test]
fn wwvb_synth() {
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| {
        stations::encode_wwvb(u, -1, false, (false, false))
    });
    let frames = keyed_run(&keyed::WWVB, &codes, 60_000, first, 0.12, 1);
    let good: Vec<&TimeFrame> = frames
        .iter()
        .filter(|f| f.station == "WWVB" && f.valid)
        .collect();
    assert!(!good.is_empty(), "{frames:#?}");
    for f in &good {
        assert!(f.confirmed);
        assert!(f.utc.unwrap() > first && f.utc.unwrap() < first + CDuration::minutes(4));
        assert!(f.snr_db.unwrap() > 10.0, "snr {:?}", f.snr_db);
        check_clock(f);
    }
    // Nothing else claims this 60 kHz signal.
    assert!(frames.iter().all(|f| f.station == "WWVB"), "{frames:#?}");
}

#[test]
fn dcf77_synth() {
    // The DCF77 minute sent during 08:45 UTC announces 09:46 CET.
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| {
        stations::encode_dcf77(u + CDuration::minutes(61), false)
    });
    let frames = keyed_run(&keyed::DCF77, &codes, 77_500, first, 0.1, 2);
    let good: Vec<&TimeFrame> = frames.iter().filter(|f| f.valid).collect();
    assert!(good.len() >= 2, "{frames:#?}");
    for f in &good {
        assert_eq!(f.station, "DCF77");
        assert_eq!(f.extra["timezone"], "CET");
        check_clock(f);
    }
    assert!(good
        .iter()
        .any(|f| f.utc == Some(t("2026-12-02T08:47:00Z"))));
}

#[test]
fn msf_synth_on_shared_60khz() {
    let first = t("2026-06-08T11:58:00Z");
    // BST: local = UTC + 1; each minute announces the next.
    let codes = minutes(4, first, |u| {
        stations::encode_msf(u + CDuration::minutes(61), true, 2)
    });
    let frames = keyed_run(&keyed::MSF, &codes, 60_000, first, 0.08, 3);
    let good: Vec<&TimeFrame> = frames.iter().filter(|f| f.valid).collect();
    assert!(!good.is_empty(), "{frames:#?}");
    assert!(frames.iter().all(|f| f.station == "MSF"), "{frames:#?}");
    for f in &good {
        assert_eq!(f.extra["timezone"], "BST");
        assert_eq!(f.dut1_s, Some(0.2));
        check_clock(f);
    }
    assert!(good
        .iter()
        .any(|f| f.utc == Some(t("2026-06-08T12:00:00Z"))));
}

#[test]
fn jjy_synth_40khz() {
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| stations::encode_jjy(u + CDuration::hours(9)));
    let frames = keyed_run(&keyed::JJY, &codes, 40_000, first, 0.1, 4);
    let good: Vec<&TimeFrame> = frames.iter().filter(|f| f.valid).collect();
    assert!(good.len() >= 2, "{frames:#?}");
    for f in &good {
        assert_eq!(f.station, "JJY");
        check_clock(f);
    }
}

#[test]
fn wwv_synth_and_clock() {
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| stations::encode_wwv(u, 3));
    let audio = modulate::wwv_codes_audio(&codes, 1_000.0, LEAD, CHANNEL_RATE);
    let mut iq = modulate::am_modulate(&audio, CHANNEL_RATE, 0.0, 0.8, 0.5);
    add_awgn(&mut iq, 0.05, 5);
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(10_000_000);
    dec.set_stream_start(sys(first) - Duration::from_secs_f64(LEAD));
    let frames = run(&mut dec, &iq);
    let good: Vec<&TimeFrame> = frames
        .iter()
        .filter(|f| f.valid && f.kind == FrameKind::Time)
        .collect();
    assert!(!good.is_empty(), "{frames:#?}");
    for f in &good {
        assert_eq!(f.station, "WWV");
        assert_eq!(f.dut1_s, Some(0.3));
        check_clock(f);
    }
    // BPM shares the carrier but must not claim WWV's 800 ms minute tone.
    assert!(
        frames.iter().all(|f| f.decoder != TimeDecoder::Bpm),
        "{frames:#?}"
    );
}

#[test]
fn wwvh_labelled_by_1200hz_tick() {
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| stations::encode_wwv(u, 0));
    let audio = modulate::wwv_codes_audio(&codes, 1_200.0, LEAD, CHANNEL_RATE);
    let iq = modulate::am_modulate(&audio, CHANNEL_RATE, 0.0, 0.8, 0.5);
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(5_000_000);
    let frames = run(&mut dec, &iq);
    let f = frames.iter().find(|f| f.valid).expect("WWVH frame");
    assert_eq!(f.station, "WWVH");
    // A file replay without a start time has no clock check.
    assert!(f.clock.is_none());
}

#[test]
fn bpm_minute_sync() {
    // Seconds ticks 10 ms, minute 300 ms; BPM sends 20 ms ahead of UTC.
    let mut codes = Vec::new();
    for _ in 0..4 {
        codes.push(keyed::T_MINUTE);
        codes.extend(std::iter::repeat_n(keyed::T_SHORT, 59));
    }
    let audio = modulate::tick_audio(&keyed::BPM, &codes, LEAD, 1_000.0, CHANNEL_RATE);
    let mut iq = modulate::am_modulate(&audio, CHANNEL_RATE, 0.0, 0.8, 0.5);
    add_awgn(&mut iq, 0.03, 6);
    let first = t("2026-12-02T08:45:00Z");
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(15_000_000);
    // The broadcast minute edge is 20 ms before the UTC minute.
    dec.set_stream_start(sys(first) - Duration::from_secs_f64(LEAD) - Duration::from_millis(20));
    let frames = run(&mut dec, &iq);
    let syncs: Vec<&TimeFrame> = frames
        .iter()
        .filter(|f| f.kind == FrameKind::MinuteSync)
        .collect();
    assert!(syncs.len() >= 2, "{frames:#?}");
    for f in syncs {
        assert_eq!(f.station, "BPM");
        check_clock(f);
    }
}

#[test]
fn rwm_minute_sync() {
    let mut codes = Vec::new();
    for _ in 0..4 {
        codes.push(keyed::T_MINUTE);
        codes.extend(std::iter::repeat_n(keyed::T_SHORT, 59));
    }
    let first = t("2026-12-02T08:45:00Z");
    let frames = keyed_run(&keyed::RWM, &codes, 9_996_000, first, 0.1, 7);
    let syncs: Vec<&TimeFrame> = frames
        .iter()
        .filter(|f| f.kind == FrameKind::MinuteSync)
        .collect();
    assert!(syncs.len() >= 2, "{frames:#?}");
    for f in syncs {
        assert_eq!(f.station, "RWM");
        check_clock(f);
    }
}

#[test]
fn live_clock_check_finds_a_fast_clock() {
    // DCF77 played in real time, but the local clock runs 250 ms fast.
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(4, first, |u| {
        stations::encode_dcf77(u + CDuration::minutes(61), false)
    });
    let iq = modulate::keyed_carrier_iq(&keyed::DCF77, &codes, LEAD, CHANNEL_RATE, 0.0, 0.5);
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(77_500);
    let t0 = sys(first) - Duration::from_secs_f64(LEAD) + Duration::from_millis(250);
    let mut frames = Vec::new();
    for (k, blk) in iq.chunks(1_200).enumerate() {
        // Each block "arrives" when its last sample was received.
        let arrive = t0 + Duration::from_secs_f64((k + 1) as f64 * 0.1);
        frames.extend(dec.process_at(blk, arrive));
    }
    let f = frames.iter().find(|f| f.valid).expect("DCF77 frame");
    let c = f.clock.unwrap();
    assert_eq!(c.reference.as_str(), "live");
    assert!((c.offset_ms - 250.0).abs() < 2.0, "{}", c.offset_ms);
}

#[test]
fn receiver_position_adds_propagation() {
    // MSF heard in London: about 1.5 ms ground wave from Anthorn.
    let first = t("2026-06-08T11:58:00Z");
    let codes = minutes(4, first, |u| {
        stations::encode_msf(u + CDuration::minutes(61), true, 0)
    });
    let iq = modulate::keyed_carrier_iq(&keyed::MSF, &codes, LEAD, CHANNEL_RATE, 0.0, 0.5);
    let mut dec = TimeChannelDecoder::new(CHANNEL_RATE, 0.0)
        .unwrap()
        .with_carrier(60_000);
    dec.set_receiver_position(51.5, -0.12);
    dec.set_stream_start(sys(first) - Duration::from_secs_f64(LEAD));
    let frames = run(&mut dec, &iq);
    let c = frames.iter().find(|f| f.valid).unwrap().clock.unwrap();
    assert_eq!(c.propagation_model, "ground-wave");
    assert!((c.propagation_ms - 1.5).abs() < 0.2, "{}", c.propagation_ms);
    // The synthetic signal has no delay, so the clock reads that much early.
    assert!(
        (c.offset_ms + c.propagation_ms).abs() < 2.0,
        "{}",
        c.offset_ms
    );
}

/// Decode rate against noise: WWVB minutes at falling SNR.
#[test]
fn wwvb_noise_sweep() {
    let first = t("2026-12-02T08:45:00Z");
    let codes = minutes(6, first, |u| {
        stations::encode_wwvb(u, 0, false, (false, false))
    });
    let mut report = Vec::new();
    for (sigma, need) in [(0.4f32, 3usize), (1.6, 2), (3.2, 0)] {
        let frames = keyed_run(&keyed::WWVB, &codes, 60_000, first, sigma, 9);
        let n = frames.iter().filter(|f| f.valid).count();
        report.push((sigma, n));
        assert!(n >= need, "sigma {sigma}: {n} valid minutes, want {need}");
        assert!(frames
            .iter()
            .filter(|f| f.valid)
            .all(|f| f.utc.unwrap().timestamp() % 60 == 0));
    }
    eprintln!("WWVB valid minutes by noise sigma: {report:?}");
}
