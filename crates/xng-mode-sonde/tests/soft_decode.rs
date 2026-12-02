//! Soft-decision path: erasure retries, hints from earlier frames, and the
//! soft demodulator under clock error, noise and frequency offset.
//!
//! The frame is the published rs1729/RS K1930293 oracle frame (same vector
//! as `frame_decode.rs` and `demod_synth.rs`); IQ is self-generated with
//! the crate's modulator (see PROVENANCE.md).

use xng_mode_sonde::soft::SoftFrame;
use xng_mode_sonde::softdec::{DecodeOptions, SoftDecoder};
use xng_mode_sonde::{modulate, rs, whitening, SondeChannelDecoder, CHANNEL_RATE};

const FRAME1_DEWHITENED_HEX: &str = "8635f44093df1a602c87e0fa0521e8943d9cef4c7a67393f6d39fb546461f2111b6447ab79a746c80350cda5344157f8c0c12234f46902220f792816174b313933303239331a00000300000a00002f0007322ce53e31991abf12dada3eb68468c16755d51c7a2a15310216060245f302000d08a31607821e08bb210219060243f302000000000000000000000000000000220d7c1e0807d03cdc071fd81ddb19d70a8d0eb602b60cb518d40692ff00ff00ff001c277d59b8d83301ff0f881f0f38f4fe18b283038735ff000000003eb8ff4947201e6e3aff55415f13fc6e005440440cf100009e9f7406f85800832b631719d70010bebc172a8b00000000000000000000000000000000000000000000a48b7b15366181193ef05d07e1245b1be0f721f801f60804107b0b76110000000000000000000000000000000000ecc7";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn on_air(dewhitened: &[u8]) -> Vec<u8> {
    let mut buf = dewhitened.to_vec();
    whitening::xor_mask(&mut buf, 0);
    buf
}

/// A soft frame from on-air bytes: every bit at +/-1.0 except the listed
/// byte positions, which are inverted (wrong) with confidence `conf`.
fn soft_frame(dewhitened: &[u8], wrong: &[usize], conf: f32, sample_index: u64) -> SoftFrame {
    let bytes = on_air(dewhitened);
    let mut soft = Vec::with_capacity(bytes.len() * 8);
    for (i, &b) in bytes.iter().enumerate() {
        for k in 0..8 {
            let one = (b >> k) & 1 == 1;
            let v = if one { 1.0 } else { -1.0 };
            soft.push(if wrong.contains(&i) { -v * conf } else { v });
        }
    }
    SoftFrame {
        soft,
        sample_index,
        sync_score: 1.0,
    }
}

/// Frame positions of the first `n` message symbols of codeword `which`.
fn codeword_positions(which: usize, n: usize) -> Vec<usize> {
    (0..n).map(|i| rs::MSG_POS + 2 * i + which).collect()
}

#[test]
fn erasures_fix_more_errors_than_hard_decoding() {
    let frame = hex(FRAME1_DEWHITENED_HEX);
    // 18 bad bytes in codeword 1: past the hard limit of 12, but they are
    // the least confident bytes, so erasing them recovers the frame.
    let wrong = codeword_positions(0, 18);
    let sf = soft_frame(&frame, &wrong, 0.1, 0);

    let mut hard = SoftDecoder::with_options(DecodeOptions {
        erasures: false,
        hints: false,
    });
    let h = hard.decode(&sf);
    assert!(
        h.as_ref().is_none_or(|d| !d.rs.ok()),
        "hard decoding must fail"
    );

    let mut soft = SoftDecoder::new();
    let d = soft.decode(&sf).expect("soft decode");
    assert!(d.rs.ok());
    assert_eq!(d.wire_bytes, frame);
    assert_eq!(d.frame.serial, "K1930293");
}

#[test]
fn hints_from_earlier_frames_fix_confident_errors() {
    let frame = hex(FRAME1_DEWHITENED_HEX);
    let mut dec = SoftDecoder::new();
    // Two clean frames one second apart teach the decoder what repeats.
    for k in 0..2u64 {
        assert!(dec
            .decode(&soft_frame(&frame, &[], 1.0, k * 48_000))
            .is_some());
    }
    // Then 16 confident errors in each codeword, in bytes that held the
    // same value both times (serial, block headers, padding), so erasures
    // cannot find them.
    let mut wrong: Vec<usize> = (0x3D..0x45).collect(); // serial
    wrong.extend(0x12D..0x13D); // padding block
    wrong.extend([0x39, 0x3A, 0x65, 0x66, 0x93, 0x94]);
    let sf = soft_frame(&frame, &wrong, 1.0, 2 * 48_000);

    let mut fresh = SoftDecoder::new();
    assert!(
        fresh.decode(&sf).is_none_or(|d| !d.rs.ok()),
        "no history: must fail"
    );

    let d = dec.decode(&sf).expect("decode with hints");
    assert!(d.rs.ok());
    assert_eq!(d.wire_bytes, frame);
}

/// The oracle frame with another serial: STATUS CRC and both RS parity
/// blocks recomputed (parity by erasure decoding, which is encoding).
fn other_sonde(frame: &[u8], serial: &[u8; 8]) -> Vec<u8> {
    let mut f = frame.to_vec();
    f[0x3D..0x45].copy_from_slice(serial);
    let crc = xng_mode_sonde::crc::crc16(&f[0x3B..0x63]);
    f[0x63..0x65].copy_from_slice(&crc.to_le_bytes());
    let code = rs::Rs41Rs::new();
    let parity: Vec<usize> = (0..rs::R).collect();
    for which in 0..2 {
        let (mut cw, _) = code.gather_with_positions(&f, which);
        code.decode_errata(&mut cw, &parity).unwrap();
        code.scatter_codeword(&mut f, which, &cw);
    }
    f
}

#[test]
fn hints_never_force_an_earlier_sondes_bytes() {
    // Learn one sonde, then hear another on the same channel with some
    // weak bytes: the hints carry the first sonde's serial, but the result
    // must be the second sonde's frame (RS and CRC decide, not the hints).
    let a = hex(FRAME1_DEWHITENED_HEX);
    let b = other_sonde(&a, b"T1234567");
    let mut dec = SoftDecoder::new();
    for k in 0..3u64 {
        dec.decode(&soft_frame(&a, &[], 1.0, k * 48_000)).unwrap();
    }
    let wrong = codeword_positions(1, 14);
    let d = dec
        .decode(&soft_frame(&b, &wrong, 0.1, 3 * 48_000))
        .expect("decode");
    assert_eq!(d.frame.serial, "T1234567");
    assert_eq!(d.wire_bytes, b);
    // And the next frame of the new sonde decodes on its own history.
    let d = dec.decode(&soft_frame(&b, &[], 1.0, 4 * 48_000)).unwrap();
    assert_eq!(d.frame.serial, "T1234567");
}

/// Deterministic Gaussian noise.
fn noise(n: usize, sd: f32, seed: u64) -> Vec<num_complex::Complex<f32>> {
    let mut s = seed | 1;
    let mut u = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    (0..n)
        .map(|_| {
            let (a, b) = (u(), u());
            let r = (-2.0 * a.ln()).sqrt();
            let t = std::f64::consts::TAU * b;
            num_complex::Complex::new((r * t.cos()) as f32 * sd, (r * t.sin()) as f32 * sd)
        })
        .collect()
}

#[test]
fn demod_follows_a_symbol_clock_200_ppm_off_synth_iq() {
    // Modulate at 48 kS/s * (1 + 200e-6) but decode as 48 kS/s: the
    // symbol clock runs 200 ppm slow, half a symbol over the frame.
    let frame = hex(FRAME1_DEWHITENED_HEX);
    let mut iq = noise(4_800, 0.01, 3);
    iq.extend(modulate::burst_iq(
        &on_air(&frame),
        CHANNEL_RATE * (1.0 + 200e-6),
        0.0,
        1.0,
    ));
    iq.extend(noise(4_800, 0.01, 4));
    let mut dec = SondeChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let frames = dec.process(&iq);
    assert_eq!(frames.len(), 1);
    assert!(frames[0].rs.ok());
    assert_eq!(frames[0].frame.frame_num, 5910);
}

#[test]
fn weak_offset_burst_decodes_synth_iq() {
    // About 9 dB Eb/N0 (noise variance = fs / (baud * Eb/N0) for a unit
    // carrier) and 2 kHz off the channel center. Earlier bursts let the
    // carrier estimate settle, as a real sonde's once-a-second bursts do.
    let frame = hex(FRAME1_DEWHITENED_HEX);
    let ebno = 10f64.powf(9.0 / 10.0);
    let sd = ((CHANNEL_RATE / (4_800.0 * ebno)) / 2.0).sqrt() as f32;
    let burst = modulate::burst_iq(&on_air(&frame), CHANNEL_RATE, 2_000.0, 1.0);
    let mut dec = SondeChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut decoded = 0;
    for k in 0..4u64 {
        let mut iq = noise(burst.len() + 16_000, sd, 10 + k);
        for (v, s) in iq[8_000..].iter_mut().zip(&burst) {
            *v += s;
        }
        decoded += dec.process(&iq).len();
    }
    assert!(decoded >= 3, "decoded {decoded} of 4 weak bursts");
}
