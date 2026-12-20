//! Shared front end vs per-channel DDCs: a 10.5 kbps and a 600 bps P-channel
//! in one wideband capture must decode through [`AeroMultiChannelDecoder`]
//! (fed samples, or fed a shared block transform) as they do through one
//! [`AeroChannelDecoder`] each, every channel at its own rate.

use num_complex::Complex;
use xng_dsp::FastConvPlan;
use xng_mode_aero::frame::FrameEncoder;
use xng_mode_aero::modulate::modulate;
use xng_mode_aero::multi::AeroMultiChannelDecoder;
use xng_mode_aero::oqpsk::{hr_frame_bits, modulate_oqpsk, BIT_RATE};
use xng_mode_aero::{su, AeroChannelDecoder, AeroEvent};

const FS: f64 = 240_000.0;
/// Off the 2.5 kHz raster and off bin centres, as on air.
const OFFSETS: [f64; 2] = [40_000.0 + 80.0, -50_000.0 + 30.0];

fn acars_user(tail: &str) -> Vec<u8> {
    let mut user = vec![0xFF, 0xFF];
    user.extend(xng_acars::block::build('2', tail, None, "B6", 'A', None, None, "/MULTI TEST", false));
    user
}

/// 10.5 kbps: pseudorandom run-in for carrier lock, then the payload frames.
fn hr_bits(tail: &str) -> Vec<u8> {
    let mut sus = su::build_isu_chain(0xA1B2C3, 0x44, 1, 7, &acars_user(tail));
    while !sus.len().is_multiple_of(26) {
        sus.push(su::fill_su());
    }
    let mut enc = FrameEncoder::new(BIT_RATE);
    let mut idle = 0x1234_5678_9abc_def0u64;
    let mut bits: Vec<u8> = (0..18_000)
        .map(|_| {
            idle = idle.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((idle >> 33) & 1) as u8
        })
        .collect();
    for (f, chunk) in sus.chunks(26).enumerate() {
        bits.extend(hr_frame_bits(&mut enc, &chunk.concat(), f as u8));
    }
    bits.extend((0..400).map(|i| (i % 2) as u8));
    bits
}

/// 600 bps: frames of fill SUs to lead in, then the payload.
fn low_bits(tail: &str) -> Vec<u8> {
    let mut sus = su::build_isu_chain(0x0D0E0F, 0x44, 1, 7, &acars_user(tail));
    while !sus.len().is_multiple_of(6) {
        sus.push(su::fill_su());
    }
    let mut enc = FrameEncoder::new(600);
    let mut bits: Vec<u8> = (0..160).map(|i| (i % 2) as u8).collect();
    let fill: Vec<u8> = (0..6).flat_map(|_| su::fill_su()).collect();
    for f in 0..2u8 {
        bits.extend(enc.encode(&fill, f));
    }
    for (f, chunk) in sus.chunks(6).enumerate() {
        bits.extend(enc.encode(&chunk.concat(), f as u8 + 2));
    }
    bits.extend((0..64).map(|i| (i % 2) as u8));
    bits
}

fn capture() -> Vec<Complex<f32>> {
    let hr = modulate_oqpsk(&hr_bits("HR-TEN"), FS, OFFSETS[0], 0.4);
    let low = modulate(&low_bits("LO-SIX"), 600.0, FS, OFFSETS[1], 0.4);
    let mut x = vec![Complex::new(0.0f32, 0.0); hr.len().max(low.len())];
    for (w, s) in x.iter_mut().zip(hr) {
        *w += s;
    }
    for (w, s) in x.iter_mut().zip(low) {
        *w += s;
    }
    let mut seed = 0x0102_0304_0506_0708u64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed as f32 / u64::MAX as f32) * 2.0 - 1.0) * 0.01
    };
    for s in &mut x {
        *s += Complex::new(noise(), noise());
    }
    x
}

/// What identifies an event: its rate, its user data and its ACARS check.
type Key = (u32, Vec<u8>, Option<bool>);

fn keys(events: &[AeroEvent]) -> Vec<Key> {
    events.iter().map(|e| (e.bit_rate, e.user.data.clone(), e.acars.as_ref().map(|a| a.crc_ok))).collect()
}

fn tail_ok(events: &[AeroEvent], tail: &str) -> bool {
    events.iter().any(|e| e.acars.as_ref().is_some_and(|a| a.crc_ok && a.core.tail.as_deref() == Some(tail)))
}

/// Overlap-save blocks of `x` as a shared capture cuts them: block `i` is
/// the input from `i·H − V`, the stream starting with `V` zeros of history
/// and padded with zeros past its end.
fn blocks(p: &FastConvPlan, x: &[Complex<f32>]) -> Vec<Vec<Complex<f32>>> {
    let h = p.hop();
    let mut s = vec![Complex::new(0.0, 0.0); p.v];
    s.extend_from_slice(x);
    s.resize(s.len() + 2 * p.n, Complex::new(0.0, 0.0));
    (0..).map(|i| i * h).take_while(|&o| o + p.n <= s.len()).map(|o| s[o..o + p.n].to_vec()).collect()
}

#[test]
fn shared_front_end_decodes_each_channel_at_its_own_rate() {
    let x = capture();

    let mut multi = AeroMultiChannelDecoder::new(FS, &OFFSETS).unwrap();
    assert!(multi.fastconv().is_some(), "{}", multi.describe_front());
    let mut shared: Vec<Vec<AeroEvent>> = vec![Vec::new(), Vec::new()];
    for chunk in x.chunks(65_536) {
        for (k, e) in multi.process(chunk).into_iter().enumerate() {
            shared[k].extend(e);
        }
    }
    for (k, e) in multi.finish().into_iter().enumerate() {
        shared[k].extend(e);
    }

    let mut single: Vec<Vec<AeroEvent>> = vec![Vec::new(), Vec::new()];
    for (k, &off) in OFFSETS.iter().enumerate() {
        let mut dec = AeroChannelDecoder::new(FS, off).unwrap();
        for chunk in x.chunks(65_536) {
            single[k].extend(dec.process(chunk));
        }
    }

    for (path, got) in [("shared", &shared), ("per-channel", &single)] {
        assert!(tail_ok(&got[0], "HR-TEN"), "{path}: no 10.5 kbps ACARS");
        assert!(tail_ok(&got[1], "LO-SIX"), "{path}: no 600 bps ACARS");
        assert!(got[0].iter().all(|e| e.bit_rate == BIT_RATE), "{path}: crosstalk on the 10.5 kbps channel");
        assert!(got[1].iter().all(|e| e.bit_rate == 600), "{path}: crosstalk on the 600 bps channel");
    }
    for k in 0..2 {
        assert!(shared[k].len() >= single[k].len(), "channel {k}: shared {} < per-channel {}", shared[k].len(), single[k].len());
    }
}

#[test]
fn a_shared_block_transform_decodes_what_the_samples_do() {
    let x = capture();
    let plan = FastConvPlan::for_channels(FS, &[AeroMultiChannelDecoder::FASTCONV_USE], &OFFSETS).unwrap();

    let mut own = AeroMultiChannelDecoder::new_on_plan(plan.clone(), &OFFSETS).unwrap();
    let mut want: Vec<Vec<AeroEvent>> = vec![Vec::new(), Vec::new()];
    for chunk in x.chunks(50_000) {
        for (k, e) in own.process(chunk).into_iter().enumerate() {
            want[k].extend(e);
        }
    }
    for (k, e) in own.finish().into_iter().enumerate() {
        want[k].extend(e);
    }

    let mut fed = AeroMultiChannelDecoder::new_on_plan(plan.clone(), &OFFSETS).unwrap();
    let mut got: Vec<Vec<AeroEvent>> = vec![Vec::new(), Vec::new()];
    for (i, b) in blocks(&plan, &x).iter().enumerate() {
        let bins = fed.fastconv().unwrap().transform(b);
        for (k, e) in fed.process_spectrum(i as u64, &bins).unwrap().into_iter().enumerate() {
            got[k].extend(e);
        }
    }
    assert!(fed.finish().iter().all(Vec::is_empty), "a front end fed spectra holds nothing back");
    for k in 0..2 {
        assert!(!want[k].is_empty(), "channel {k} decoded nothing");
        assert_eq!(keys(&got[k]), keys(&want[k]), "channel {k}");
    }
}
