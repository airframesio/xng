//! End-to-end checks: the synthetic transmitter (`modulate`) through the
//! real receiver.

use num_complex::Complex;
use xng_mode_atv::modulate::{add_noise, composite, psnr, simulate, test_pattern, SimConfig};
use xng_mode_atv::{AtvConfig, AtvDecoder, AtvEvent, Demod, Standard, VideoFrame, VideoReport};

struct Run {
    locks: Vec<VideoReport>,
    lost: Vec<VideoReport>,
    frames: Vec<std::sync::Arc<VideoFrame>>,
    last: Option<VideoReport>,
}

fn run_with(iq: &[Complex<f32>], rate: f64, cfg: AtvConfig, chunk: usize) -> Run {
    let mut dec = AtvDecoder::with_config(rate, cfg).unwrap();
    let mut r = Run {
        locks: vec![],
        lost: vec![],
        frames: vec![],
        last: None,
    };
    for c in iq.chunks(chunk) {
        for ev in dec.process(c) {
            match ev {
                AtvEvent::Lock(x) => r.locks.push(x),
                AtvEvent::Lost(x) => r.lost.push(x),
                AtvEvent::Frame(f) => r.frames.push(f),
                AtvEvent::Status(_) => {}
            }
        }
    }
    r.last = dec.report();
    r
}

fn run(iq: &[Complex<f32>], rate: f64) -> Run {
    run_with(iq, rate, AtvConfig::default(), 65536)
}

/// Mean color of a small patch around a point given as picture fractions.
fn patch(f: &VideoFrame, fx: f64, fy: f64) -> [f32; 3] {
    let (cx, cy) = ((fx * f.width as f64) as usize, (fy * f.height as f64) as usize);
    let mut acc = [0f32; 3];
    let mut n = 0.0;
    for y in cy - 4..cy + 4 {
        for x in cx - 4..cx + 4 {
            let i = (y * f.width + x) * 3;
            for k in 0..3 {
                acc[k] += f.rgb[i + k] as f32;
            }
            n += 1.0;
        }
    }
    acc.map(|v| v / n)
}

fn assert_bars(f: &VideoFrame, tol: f32) {
    let bars: [[f32; 3]; 8] = [
        [191., 191., 191.],
        [191., 191., 0.],
        [0., 191., 191.],
        [0., 191., 0.],
        [191., 0., 191.],
        [191., 0., 0.],
        [0., 0., 191.],
        [16., 16., 16.],
    ];
    for (i, want) in bars.iter().enumerate() {
        let got = patch(f, (i as f64 + 0.5) / 8.0, 0.25);
        for k in 0..3 {
            assert!(
                (got[k] - want[k]).abs() < tol,
                "bar {i} channel {k}: got {got:?}, want {want:?}"
            );
        }
    }
}

#[test]
fn pal_color_at_20_msps() {
    let card = test_pattern(Standard::Pal);
    let mut cfg = SimConfig::new(Standard::Pal, 20.0e6);
    cfg.duration_s = 0.16;
    let r = run(&simulate(&cfg, &card), 20.0e6);
    assert_eq!(r.locks.len(), 1);
    assert!(r.lost.is_empty());
    let rep = r.last.unwrap();
    assert_eq!(rep.standard, Standard::Pal);
    assert!((rep.line_hz - 15_625.0).abs() < 0.5, "{}", rep.line_hz);
    assert!((rep.field_hz.unwrap() - 50.0).abs() < 0.01);
    assert_eq!(rep.field_lines, Some(312.5));
    assert_eq!(rep.interlaced, Some(true));
    assert!(rep.color && !rep.inverted && rep.v_lock);
    assert!(rep.lock > 0.98);
    let dev = rep.deviation_hz.unwrap();
    assert!((dev - 4.0e6).abs() < 0.2e6, "{dev}");
    assert!(rep.carrier_offset_hz.unwrap().abs() < 50e3);
    assert!(rep.snr_db > 40.0);
    let f = r.frames.last().expect("a picture");
    assert_eq!((f.width, f.height), (768, 576));
    assert!(f.color);
    let q = psnr(&f.luma(), &card.luma());
    assert!(q > 23.0, "luma PSNR {q:.1} dB");
    assert_bars(f, 30.0);
}

#[test]
fn ntsc_color_at_10_msps() {
    let card = test_pattern(Standard::Ntsc);
    let mut cfg = SimConfig::new(Standard::Ntsc, 10.0e6);
    cfg.duration_s = 0.14;
    // Tuned to the middle of the carrier's swing, as a receiver on the
    // channel frequency is: a 10 MS/s capture has no room to spare.
    cfg.carrier_offset_hz = -0.9e6;
    let r = run(&simulate(&cfg, &card), 10.0e6);
    assert_eq!(r.locks.len(), 1);
    let rep = r.last.unwrap();
    assert_eq!(rep.standard, Standard::Ntsc);
    assert!((rep.line_hz - 15_734.27).abs() < 0.5, "{}", rep.line_hz);
    assert!((rep.field_hz.unwrap() - 59.94).abs() < 0.01);
    assert_eq!(rep.interlaced, Some(true));
    assert!(rep.color);
    let f = r.frames.last().expect("a picture");
    assert_eq!((f.width, f.height), (640, 480));
    let q = psnr(&f.luma(), &card.luma());
    assert!(q > 23.0, "luma PSNR {q:.1} dB");
    // A 10 MS/s capture cuts into the FM sidebands that carry the chroma,
    // by an amount that depends on the brightness, so saturation is only
    // roughly right; the hues must be.
    assert_bars(f, 60.0);
}

#[test]
fn inverted_and_off_tune() {
    let card = test_pattern(Standard::Pal);
    let mut cfg = SimConfig::new(Standard::Pal, 16.0e6);
    cfg.duration_s = 0.14;
    cfg.invert = true;
    cfg.carrier_offset_hz = 800e3;
    cfg.deviation_hz = 3.0e6;
    let r = run(&simulate(&cfg, &card), 16.0e6);
    let rep = r.last.expect("lock");
    assert_eq!(rep.standard, Standard::Pal);
    assert!(rep.inverted);
    assert!((rep.carrier_offset_hz.unwrap() - 800e3).abs() < 60e3, "{:?}", rep.carrier_offset_hz);
    assert!((rep.deviation_hz.unwrap() - 3.0e6).abs() < 0.2e6);
    let f = r.frames.last().expect("a picture");
    assert!(psnr(&f.luma(), &card.luma()) > 22.0);
}

#[test]
fn progressive_camera_and_line_rate_error() {
    let card = test_pattern(Standard::Ntsc);
    let mut cfg = SimConfig::new(Standard::Ntsc, 12.0e6);
    cfg.duration_s = 0.14;
    cfg.interlaced = false;
    cfg.line_rate_ppm = 120.0;
    let r = run(&simulate(&cfg, &card), 12.0e6);
    let rep = r.last.expect("lock");
    assert_eq!(rep.standard, Standard::Ntsc);
    assert_eq!(rep.interlaced, Some(false));
    assert_eq!(rep.field_lines, Some(262.0));
    let want = Standard::Ntsc.line_hz() * (1.0 + 120e-6);
    assert!((rep.line_hz - want).abs() < 0.5, "{} vs {want}", rep.line_hz);
    // Only the first field's rows exist; they are doubled.
    let f = r.frames.last().expect("a picture");
    let w = f.width * 3;
    assert_eq!(f.rgb[100 * w..101 * w], f.rgb[101 * w..102 * w]);
}

#[test]
fn locks_in_noise_and_names_the_system() {
    for std in Standard::ALL {
        let card = test_pattern(std);
        let mut cfg = SimConfig::new(std, 20.0e6);
        cfg.duration_s = 0.16;
        cfg.cnr_db = Some(8.0);
        let r = run(&simulate(&cfg, &card), 20.0e6);
        let rep = r.last.unwrap_or_else(|| panic!("{std}: no lock at 8 dB"));
        assert_eq!(rep.standard, std);
        assert!(rep.lock > 0.9, "{std}: lock {}", rep.lock);
        assert!(r.lost.is_empty());
        let f = r.frames.last().expect("a picture");
        let q = psnr(&f.luma(), &card.luma());
        assert!(q > 17.0, "{std}: luma PSNR {q:.1} dB at 8 dB CNR");
    }
}

#[test]
fn no_lock_on_noise_or_a_bare_carrier() {
    let n = 3_000_000;
    let mut noise = vec![Complex::new(0.0f32, 0.0); n];
    add_noise(&mut noise, 0.5, 0.0, 7);
    let r = run(&noise, 10.0e6);
    assert!(r.locks.is_empty() && r.frames.is_empty());

    // A carrier with a tone on it, in noise.
    let mut cw: Vec<Complex<f32>> = (0..n)
        .map(|i| {
            let ph = 0.3 * (i as f32 * 0.002).sin() + i as f32 * 0.1;
            Complex::new(0.5 * ph.cos(), 0.5 * ph.sin())
        })
        .collect();
    add_noise(&mut cw, 0.5, 15.0, 9);
    let r = run(&cw, 10.0e6);
    assert!(r.locks.is_empty() && r.frames.is_empty());

    for demod in [Demod::Fm, Demod::Am] {
        let cfg = AtvConfig {
            demod,
            ..Default::default()
        };
        let r = run_with(&noise, 10.0e6, cfg, 65536);
        assert!(r.locks.is_empty(), "{demod:?}");
    }
}

#[test]
fn reports_loss_and_locks_again() {
    let card = test_pattern(Standard::Pal);
    let mut cfg = SimConfig::new(Standard::Pal, 10.0e6);
    cfg.duration_s = 0.1;
    cfg.cnr_db = Some(25.0);
    let burst = simulate(&cfg, &card);
    let mut gap = vec![Complex::new(0.0f32, 0.0); 600_000];
    add_noise(&mut gap, 0.5, 0.0, 3);
    let mut iq = burst.clone();
    iq.extend_from_slice(&gap);
    iq.extend_from_slice(&burst);
    let r = run(&iq, 10.0e6);
    assert_eq!(r.locks.len(), 2, "two locks");
    assert_eq!(r.lost.len(), 1, "one loss");
    assert!(r.last.is_some());
}

#[test]
fn chunk_size_does_not_change_the_result() {
    let card = test_pattern(Standard::Ntsc);
    let mut cfg = SimConfig::new(Standard::Ntsc, 20.0e6);
    cfg.duration_s = 0.1;
    cfg.cnr_db = Some(20.0);
    let iq = simulate(&cfg, &card);
    let a = run_with(&iq, 20.0e6, AtvConfig::default(), 65536);
    let b = run_with(&iq, 20.0e6, AtvConfig::default(), 4099);
    // The level is averaged over whole chunks; everything else must match.
    let same = |r: &Run| -> Vec<VideoReport> {
        r.locks
            .iter()
            .cloned()
            .map(|mut x| {
                x.level_dbfs = 0.0;
                x
            })
            .collect()
    };
    assert_eq!(same(&a), same(&b));
    assert_eq!(a.frames.len(), b.frames.len());
    assert_eq!(a.frames.last().unwrap().rgb, b.frames.last().unwrap().rgb);
}

#[test]
fn narrow_capture_gives_a_gray_picture() {
    // 4 MS/s cannot carry the subcarrier: still locks, no color.
    let card = test_pattern(Standard::Pal);
    let mut cfg = SimConfig::new(Standard::Pal, 4.0e6);
    cfg.duration_s = 0.14;
    cfg.deviation_hz = 1.5e6;
    let r = run(&simulate(&cfg, &card), 4.0e6);
    let rep = r.last.expect("lock");
    assert_eq!(rep.standard, Standard::Pal);
    assert!(!rep.color);
    let f = r.frames.last().expect("a picture");
    assert!(!f.color);
    assert!(f.rgb.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]));
    assert!(AtvDecoder::new(1.0e6).is_err());
}

#[test]
fn am_video() {
    // Negative-modulation AM: sync tips at full carrier, white at 20 %.
    let std = Standard::Pal;
    let card = test_pattern(std);
    let rate = 12.0e6;
    let mut cfg = SimConfig::new(std, rate);
    cfg.color = false;
    let n = (0.14 * rate) as usize;
    let comp = composite(&cfg, &card, rate, n);
    let depth = std.sync_depth() as f32;
    let mut iq: Vec<Complex<f32>> = comp
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let a = 0.6 * (1.0 - 0.8 * (v + depth) / (1.0 + depth));
            let ph = i as f32 * 0.01;
            Complex::new(a * ph.cos(), a * ph.sin())
        })
        .collect();
    add_noise(&mut iq, 0.3, 30.0, 5);
    let cfg = AtvConfig {
        demod: Demod::Am,
        ..Default::default()
    };
    let r = run_with(&iq, rate, cfg, 65536);
    let rep = r.last.expect("lock");
    assert_eq!(rep.standard, std);
    assert_eq!(rep.demod, Demod::Am);
    assert!(rep.inverted, "sync is the carrier peak");
    assert!(rep.deviation_hz.is_none());
    let f = r.frames.last().expect("a picture");
    assert!(psnr(&f.luma(), &card.luma()) > 20.0);
}

#[test]
fn dropped_samples_do_not_lose_the_lock() {
    // A receiver that drops samples shifts every later sync pulse at once.
    let card = test_pattern(Standard::Pal);
    let mut cfg = SimConfig::new(Standard::Pal, 10.0e6);
    cfg.duration_s = 0.2;
    cfg.cnr_db = Some(25.0);
    let mut iq = simulate(&cfg, &card);
    iq.drain(1_000_000..1_000_277);
    iq.drain(1_400_000..1_403_111);
    let r = run(&iq, 10.0e6);
    assert_eq!(r.locks.len(), 1);
    assert!(r.lost.is_empty(), "the lock held");
    let rep = r.last.unwrap();
    assert_eq!(rep.resyncs, 2);
    assert!(rep.lock > 0.9);
    let f = r.frames.last().expect("a picture");
    assert!(psnr(&f.luma(), &card.luma()) > 20.0, "the picture is whole again");
}

#[test]
fn messages_name_the_fpv_channel() {
    let card = test_pattern(Standard::Ntsc);
    let mut cfg = SimConfig::new(Standard::Ntsc, 10.0e6);
    cfg.duration_s = 0.14;
    cfg.carrier_offset_hz = -0.9e6;
    let r = run(&simulate(&cfg, &card), 10.0e6);
    let ev = AtvEvent::Lock(r.locks[0].clone());
    let prov = xng_types::Provenance {
        station: xng_types::StationIdentity::new("TEST"),
        app: xng_types::AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let details = |freq: u64| {
        let m = xng_mode_atv::to_message(&ev, freq, prov.clone()).unwrap();
        match m.body {
            xng_types::MessageBody::Drone { protocol, kind, details } => {
                assert_eq!(protocol, "analog-video");
                assert_eq!(kind, "video_lock");
                details
            }
            other => panic!("{other:?}"),
        }
    };
    // Names come from the channel plans shared with the FPV detector.
    let d = details(5_800_000_000);
    assert_eq!(d["channel_label"], "F4");
    assert_eq!(d["band"], "F");
    assert_eq!(d["channel"], 4);
    assert_eq!(d["id"], "5800000000");
    assert_eq!(d["video_url"], "/video?f=5800000000");
    assert_eq!(details(5_925_000_000)["channel_label"], "E7");
    // Off the channel plans: reported without a channel name.
    assert!(details(1_090_000_000).get("channel_label").is_none());
}
