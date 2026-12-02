//! Band detector on SELF-GENERATED wideband IQ: an RS41 burst once a second
//! somewhere in a 960 kS/s capture, plus noise and a plain carrier. The
//! detector must open a decoder on the sonde (not the carrier), decode its
//! frames, and close the decoder again once the sonde goes quiet.

use num_complex::Complex;
use xng_mode_sonde::scanner::{CloseReason, ScanConfig, ScanEvent, SondeScanner};
use xng_mode_sonde::{modulate, whitening, SondeFrame};

const FRAME_HEX: &str = "8635f44093df1a602c87e0fa0521e8943d9cef4c7a67393f6d39fb546461f2111b6447ab79a746c80350cda5344157f8c0c12234f46902220f792816174b313933303239331a00000300000a00002f0007322ce53e31991abf12dada3eb68468c16755d51c7a2a15310216060245f302000d08a31607821e08bb210219060243f302000000000000000000000000000000220d7c1e0807d03cdc071fd81ddb19d70a8d0eb602b60cb518d40692ff00ff00ff001c277d59b8d83301ff0f881f0f38f4fe18b283038735ff000000003eb8ff4947201e6e3aff55415f13fc6e005440440cf100009e9f7406f85800832b631719d70010bebc172a8b00000000000000000000000000000000000000000000a48b7b15366181193ef05d07e1245b1be0f721f801f60804107b0b76110000000000000000000000000000000000ecc7";

const RATE: f64 = 960_000.0;
const CENTER: u64 = 403_000_000;

struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f32 {
        // Sum of four uniforms: close enough to Gaussian for a noise floor.
        let mut s = 0.0;
        for _ in 0..4 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s += ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
        }
        s
    }
}

/// `seconds` of capture: an RS41 burst at `sonde_hz` each second while
/// `t < sonde_until`, a carrier at `cw_hz`, noise everywhere.
fn capture(seconds: usize, sonde_hz: u64, sonde_until: usize, cw_hz: u64, seed: u64) -> Vec<Complex<f32>> {
    let frame: Vec<u8> = (0..FRAME_HEX.len()).step_by(2).map(|i| u8::from_str_radix(&FRAME_HEX[i..i + 2], 16).unwrap()).collect();
    let mut on_air = frame.clone();
    whitening::xor_mask(&mut on_air, 0);
    let burst = modulate::burst_iq(&on_air, RATE, sonde_hz as f64 - CENTER as f64, 0.5);
    let per_s = RATE as usize;
    let mut noise = Noise(seed);
    let cw_step = std::f64::consts::TAU * (cw_hz as f64 - CENTER as f64) / RATE;
    let mut out = Vec::with_capacity(seconds * per_s);
    for s in 0..seconds {
        for n in 0..per_s {
            let mut x = Complex::new(noise.next() * 0.05, noise.next() * 0.05);
            if s < sonde_until && n < burst.len() {
                x += burst[n];
            }
            let ph = cw_step * (s * per_s + n) as f64;
            x += Complex::new(ph.cos() as f32, ph.sin() as f32) * 0.2;
            out.push(x);
        }
    }
    out
}

fn run(scanner: &mut SondeScanner, iq: &[Complex<f32>]) -> (Vec<u64>, Vec<ScanEvent>) {
    let mut frames = Vec::new();
    let mut events = Vec::new();
    for chunk in iq.chunks(65_536) {
        for f in scanner.process(chunk) {
            let SondeFrame::Rs41(d) = &f.decoded else { panic!("expected an RS41 frame") };
            assert_eq!(d.frame.serial, "K1930293");
            scanner.note_frame(f.freq_hz, "rs41", Some(&d.frame.serial), false);
            frames.push(f.freq_hz);
        }
        events.extend(scanner.take_events());
    }
    (frames, events)
}

fn test_config() -> ScanConfig {
    ScanConfig { lost_s: 3.0, no_decode_s: 4.0, ..ScanConfig::default() }
}

#[test]
fn opens_decodes_and_closes_a_sonde_synth_iq() {
    let iq = capture(20, 403_210_000, 6, 402_850_000, 1);
    let mut s = SondeScanner::new(RATE, CENTER, test_config()).unwrap();
    // First seconds: the sonde gets a decoder within two seconds.
    let (frames, events) = run(&mut s, &iq[..(2.5 * RATE) as usize]);
    assert!(
        matches!(events.first(), Some(ScanEvent::Opened { freq_hz: 403_210_000, .. })),
        "{events:?}"
    );
    assert_eq!(s.open_channels(), vec![403_210_000], "only the sonde, not the carrier");
    let st = s.status();
    assert!(st.peaks.iter().any(|p| p.freq_hz.abs_diff(403_210_000) < 3_000), "{:?}", st.peaks);
    assert!(!st.peaks.iter().any(|p| p.freq_hz.abs_diff(402_850_000) < 3_000), "a carrier is not a sonde");
    let mut total = frames.len();

    // The rest: frames until the sonde stops, then the decoder closes.
    let (frames, events) = run(&mut s, &iq[(2.5 * RATE) as usize..]);
    total += frames.len();
    assert!(total >= 4, "decoded {total} frames");
    assert!(
        events.iter().any(|e| matches!(e, ScanEvent::Closed { freq_hz: 403_210_000, reason: CloseReason::Lost, .. })),
        "{events:?}"
    );
    assert!(s.open_channels().is_empty());
    assert_eq!(s.status().channels.len(), 0);
}

#[test]
fn lockouts_and_pinned_channels_are_left_alone_synth_iq() {
    let iq = capture(3, 403_210_000, 3, 402_850_000, 2);
    let cfg = ScanConfig { lockout: vec![(403_200_000, 403_220_000)], ..test_config() };
    let mut s = SondeScanner::new(RATE, CENTER, cfg).unwrap();
    let (frames, events) = run(&mut s, &iq);
    assert!(frames.is_empty() && events.is_empty(), "{events:?}");

    let cfg = ScanConfig { pinned: vec![403_210_000], ..test_config() };
    let mut s = SondeScanner::new(RATE, CENTER, cfg).unwrap();
    let (_, events) = run(&mut s, &iq);
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_signal_that_never_decodes_is_closed_and_skipped_synth_iq() {
    // Random-data GFSK: sonde-shaped, but never a valid frame.
    let mut noise = Noise(3);
    let bits: Vec<u8> = (0..4800 * 9).map(|_| (noise.next() > 0.0) as u8).collect();
    let mut iq = modulate::modulate_iq(&bits, RATE, -150_000.0, 0.5);
    iq.truncate(9 * RATE as usize);
    for x in iq.iter_mut() {
        *x += Complex::new(noise.next() * 0.05, noise.next() * 0.05);
    }
    let mut s = SondeScanner::new(RATE, CENTER, test_config()).unwrap();
    let (frames, events) = run(&mut s, &iq);
    assert!(frames.is_empty());
    assert!(matches!(events.first(), Some(ScanEvent::Opened { freq_hz: 402_850_000, .. })), "{events:?}");
    assert!(
        events.iter().any(|e| matches!(e, ScanEvent::Closed { freq_hz: 402_850_000, reason: CloseReason::NoDecode, .. })),
        "{events:?}"
    );
    assert_eq!(events.len(), 2, "not opened again while locked out: {events:?}");
    let st = s.status();
    assert_eq!(st.temp_lockouts.len(), 1);
    assert_eq!(st.temp_lockouts[0].freq_hz, 402_850_000);
}

#[test]
fn an_encrypted_sonde_is_closed_and_locked_out_synth_iq() {
    let iq = capture(4, 403_210_000, 4, 402_850_000, 4);
    let mut s = SondeScanner::new(RATE, CENTER, test_config()).unwrap();
    let mut events = Vec::new();
    for chunk in iq.chunks(65_536) {
        for f in s.process(chunk) {
            // As if the decoder had flagged the frame encrypted (RS41-SGM).
            s.note_frame(f.freq_hz, "rs41", Some("S1234567"), true);
        }
        events.extend(s.take_events());
    }
    assert!(
        events.iter().any(|e| matches!(e, ScanEvent::Closed { freq_hz: 403_210_000, reason: CloseReason::Encrypted, .. })),
        "{events:?}"
    );
    let st = s.status();
    assert_eq!(st.temp_lockouts.len(), 1);
    assert!(st.temp_lockouts[0].remaining_s > 3600.0);
    assert!(s.open_channels().is_empty());
}
