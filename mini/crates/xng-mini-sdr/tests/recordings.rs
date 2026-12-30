//! Real recordings through the whole chain, as if a dongle had heard them:
//! moved to where the device would tune, brought to its sample rate, with
//! noise, rounded to 8 bits.
//!
//! Fetch them with `bench/fetch-fixtures.sh`, then:
//! `cargo test -p xng-mini-sdr --test recordings -- --ignored`

use xng_mini_sdr::modes::{mode, Plan};
use xng_mini_sdr::testkit;
use xng_types::{AppInfo, Message, Provenance, StationIdentity};

struct Recording {
    mode: &'static str,
    file: &'static str,
    /// Samples a second; for audio, FM deviation.
    rate: f64,
    center_hz: u64,
    channels: &'static [u64],
    /// Only this much of it.
    seconds: f64,
}

fn play(r: Recording, noise: f32) -> Vec<Message> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let path = format!("{dir}/{}", r.file);
    let (mut iq, rate) = match path.ends_with("wav") {
        true => testkit::read_fm_wav(&path, r.rate).expect(r.file),
        false => (testkit::read(&path).expect(r.file), r.rate),
    };
    iq.truncate((r.seconds * rate) as usize);
    let plan = Plan::new(mode(r.mode).unwrap(), r.channels).unwrap();
    let src = Provenance { station: StationIdentity::new("X"), app: AppInfo::xng(), sdr: None, channel: None };
    let mut d = plan.build(&src).unwrap();
    let mut out = Vec::new();
    let off = r.center_hz as f64 - plan.center_hz as f64;
    let mut feed = |b: &[u8]| b.chunks(8192).for_each(|c| d.process(c, &mut |m| out.push(m)));
    // In parts: the upsampled copy of a long recording would not fit in memory.
    for part in iq.chunks((rate * 20.0) as usize) {
        feed(&testkit::as_dongle(part, rate, plan.rate as f64, off, 60.0, noise));
    }
    // Quiet afterwards, for decoders that work in batches.
    let quiet = vec![Default::default(); if r.mode == "navtex" { 12_000 } else { 2_000 }];
    feed(&testkit::as_dongle(&quiet, 1000.0, plan.rate as f64, 0.0, 0.0, 1.0));
    if std::env::var_os("SHOW").is_some() {
        out.iter().for_each(|m| println!("{}", serde_json::to_string(m).unwrap()));
    }
    println!("{} {}: {} messages", r.mode, r.file, out.len());
    out
}

/// `recording!(test name, least messages, noise in ADC steps, ...)`. The
/// comment on each says what xng itself gets from the original.
macro_rules! recording {
    ($name:ident, $least:expr, $noise:expr, $mode:expr, $file:expr, $rate:expr, $center:expr, $channels:expr, $seconds:expr) => {
        #[test]
        #[ignore = "needs bench/data"]
        fn $name() {
            let r = Recording { mode: $mode, file: $file, rate: $rate, center_hz: $center, channels: $channels, seconds: $seconds };
            let n = play(r, $noise).len();
            assert!(n >= $least, "{n} messages, not {}", $least);
        }
    };
}

// xng: 18
recording!(acars, 18, 4.0, "acars", "bench/data/acars_100k.cs16", 100e3, 131_550_000, &[], 120.0);
// xng: 13
recording!(vdl2, 13, 4.0, "vdl2", "bench/data/vdl2_opflasher_105k.cs16", 105e3, 136_975_000, &[], 144.0);
// xng: 1
recording!(hfdl, 1, 4.0, "hfdl", "crates/xng-mode-hfdl/tests/data/hfdl_21931khz_8s.i16", 24e3, 21_931_000, &[21_931_000], 8.0);
// xng: 45
recording!(hfdl_long, 45, 1.0, "hfdl", "bench/data/hfdl_48k.cs16", 48e3, 21_931_000, &[21_931_000], 128.0);
// xng: 335
recording!(adsb, 330, 1.0, "adsb", "bench/data/modes1.cu8", 2e6, 1_090_000_000, &[], 1.0);
// xng: 85
recording!(ais, 85, 1.0, "ais", "bench/data/ais_96k.cs16", 96e3, 162_000_000, &[], 300.0);
// xng: 119
recording!(sonde, 119, 4.0, "sonde", "bench/data/sonde_96k.cf32", 96e3, 404_000_000, &[], 120.0);
// xng: 1
recording!(sarsat, 1, 4.0, "sarsat", "bench/data/sarsat_37500.cs16", 37_500.0, 406_026_600, &[406_028_000], 1.0);
// xng: 5
recording!(dsc, 5, 4.0, "dsc", "bench/data/dsc_vhf_24000.cs8", 24e3, 156_525_000, &[], 20.0);
// xng: the first one, cut short by a lost bit
recording!(navtex, 2, 1.0, "navtex", "bench/data/navtex_62500.cs16", 62_500.0, 516_000, &[518_000], 400.0);
// xng: 1
recording!(pocsag, 1, 4.0, "pocsag", "bench/data/pocsag_1200_22050.wav", 4_500.0, 929_000_000, &[929_000_000], 60.0);
// xng: 34, with pages sent in parts joined
recording!(flex, 30, 4.0, "flex", "bench/data/flex_p2000_22050.wav", 4_800.0, 169_650_000, &[169_650_000], 60.0);
// xng: 3
recording!(eot, 3, 4.0, "eot", "bench/data/eot_pyeot_48000.wav", 3_000.0, 457_937_500, &[457_937_500], 60.0);
