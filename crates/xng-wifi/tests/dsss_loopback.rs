//! 802.11b DSSS receiver against synthesised IQ.
//!
//! The frames modulated here are the real beacons from the Open Drone ID
//! sample capture, so the bytes are externally sourced; only the
//! modulate → demodulate transform is self-consistent (there is no public
//! IQ recording of Remote ID beacons to anchor it to).

use num_complex::Complex;
use xng_wifi::dsss::{modulate, DsssReceiver, SIGNAL_1M, SIGNAL_2M};
use xng_wifi::pcap::PcapReader;

type C = Complex<f32>;

fn corpus() -> Vec<Vec<u8>> {
    let path = format!("{}/tests/data/odid_wifi_bcn_sample.pcap", env!("CARGO_MANIFEST_DIR"));
    PcapReader::open(path).unwrap().frames().map(|f| f.unwrap().data).collect()
}

/// Deterministic Gaussian noise (xorshift + Box-Muller).
struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> C {
        let (u, v) = (self.uniform(), self.uniform());
        let r = (-2.0 * u.ln()).sqrt();
        let a = std::f32::consts::TAU * v;
        C::new(r * a.cos(), r * a.sin()) * std::f32::consts::FRAC_1_SQRT_2
    }
}

/// Impair a clean burst: scale, rotate by a carrier offset, resample for a
/// clock error, pad with silence and add noise of unit power.
fn channel(burst: &[C], fs: f64, amp: f32, cfo_hz: f64, ppm: f64, rng: &mut Rng, noise: f32) -> Vec<C> {
    let lead = 3000 + (rng.uniform() * 500.0) as usize;
    let n = (burst.len() as f64 / (1.0 + ppm * 1e-6)) as usize;
    let mut out: Vec<C> = Vec::with_capacity(n + 2 * lead);
    out.extend((0..lead).map(|_| C::new(0.0, 0.0)));
    for i in 0..n {
        // Linear interpolation, so the clock error is a smooth drift
        // rather than an occasional whole-sample jump.
        let pos = i as f64 * (1.0 + ppm * 1e-6);
        let src = (pos as usize).min(burst.len() - 2);
        let f = (pos - src as f64) as f32;
        let x = burst[src] * (1.0 - f) + burst[src + 1] * f;
        let ph = (std::f64::consts::TAU * cfo_hz * i as f64 / fs) as f32;
        out.push(x * C::new(ph.cos(), ph.sin()) * amp);
    }
    out.extend((0..lead).map(|_| C::new(0.0, 0.0)));
    for x in &mut out {
        *x += rng.gauss() * noise;
    }
    out
}

fn decode_all(fs: f64, iq: &[C], chunk: usize) -> Vec<xng_wifi::dsss::DsssFrame> {
    let mut rx = DsssReceiver::new(fs).unwrap();
    rx.set_frequency(2_437_000_000);
    let mut out = Vec::new();
    for c in iq.chunks(chunk) {
        out.extend(rx.process(c));
    }
    // Flush: a tail of silence lets the last frame complete.
    out.extend(rx.process(&vec![C::new(0.0, 0.0); (fs * 0.02) as usize]));
    out
}

#[test]
fn clean_beacon_round_trips_at_common_sample_rates_synth_iq() {
    let mpdu = &corpus()[0];
    for fs in [11e6, 20e6, 22e6, 25e6, 30.72e6, 40e6] {
        for (rate, short) in [(SIGNAL_1M, false), (SIGNAL_2M, false), (SIGNAL_2M, true)] {
            let mut rng = Rng(7);
            let iq = channel(&modulate(mpdu, rate, short, fs), fs, 0.3, 0.0, 0.0, &mut rng, 0.0);
            let got = decode_all(fs, &iq, 65536);
            assert_eq!(got.len(), 1, "fs {fs} rate {rate:#x} short {short}");
            let f = &got[0];
            assert_eq!(&f.frame.data, mpdu);
            assert_eq!(f.frame.fcs_ok, Some(true));
            assert_eq!(f.frame.rate_kbps, Some(rate as u32 * 100));
            assert_eq!(f.frame.channel, Some(6));
            assert_eq!(f.short_preamble, short);
            // 0.3 amplitude is about -10.5 dBFS.
            assert!((f.level_dbfs + 10.5).abs() < 2.0, "level {}", f.level_dbfs);
        }
    }
}

#[test]
fn every_corpus_beacon_survives_noise_offset_and_drift_synth_iq() {
    let fs = 20e6;
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let mut iq = Vec::new();
    let frames = corpus();
    for (i, mpdu) in frames.iter().enumerate() {
        // ±40 ppm oscillators at 2.4 GHz: up to ~100 kHz carrier offset and
        // 40 ppm of sample clock drift. Amplitude 1 against unit noise is
        // 0 dB SNR per sample.
        let cfo = [-96e3, -30e3, 0.0, 55e3, 96e3][i % 5];
        let ppm = [-40.0, 0.0, 40.0][i % 3];
        let burst = modulate(mpdu, SIGNAL_1M, false, fs);
        iq.extend(channel(&burst, fs, 1.0, cfo, ppm, &mut rng, 1.0));
    }
    // Odd chunk size: frames straddle process() calls.
    let got = decode_all(fs, &iq, 50_001);
    let ok: Vec<_> = got.iter().filter(|f| f.frame.fcs_ok == Some(true)).collect();
    assert_eq!(ok.len(), frames.len(), "decoded {} of {}", ok.len(), frames.len());
    for (f, want) in ok.iter().zip(&frames) {
        assert_eq!(&f.frame.data, want);
    }
    // The measured carrier offset tracks the applied one.
    assert!((ok[0].cfo_hz + 96e3).abs() < 8e3, "cfo {}", ok[0].cfo_hz);
    assert!((ok[3].cfo_hz - 55e3).abs() < 8e3, "cfo {}", ok[3].cfo_hz);
}

#[test]
fn dqpsk_beacons_with_offset_synth_iq() {
    let fs = 20e6;
    let mut rng = Rng(99);
    let frames = corpus();
    let mut iq = Vec::new();
    for (i, mpdu) in frames.iter().take(8).enumerate() {
        let cfo = [-80e3, 40e3, 80e3, -10e3][i % 4];
        let burst = modulate(mpdu, SIGNAL_2M, i % 2 == 1, fs);
        // 6 dB SNR per sample.
        iq.extend(channel(&burst, fs, 2.0, cfo, 20.0, &mut rng, 1.0));
    }
    let got = decode_all(fs, &iq, 131072);
    let ok = got.iter().filter(|f| f.frame.fcs_ok == Some(true)).count();
    assert_eq!(ok, 8);
}

#[test]
fn noise_and_unrelated_signals_decode_nothing_synth_iq() {
    let fs = 20e6;
    let mut rng = Rng(42);
    // Half a second of noise, then a strong random-phase wideband signal
    // (stands in for OFDM traffic sharing the channel).
    let mut iq: Vec<C> = (0..10_000_000).map(|_| rng.gauss()).collect();
    iq.extend((0..2_000_000).map(|_| rng.gauss() * 8.0));
    let mut rx = DsssReceiver::new(fs).unwrap();
    let mut frames = 0;
    for c in iq.chunks(1 << 18) {
        frames += rx.process(c).len();
    }
    assert_eq!(frames, 0);
    assert_eq!(rx.stats().headers, 0, "a noise header passed the CRC");
}

#[test]
fn weak_signal_sensitivity_synth_iq() {
    // At -1.5 dB SNR per sample (about +11.5 dB per symbol after
    // despreading 20 samples) most beacons should still pass the FCS.
    let fs = 20e6;
    let mut rng = Rng(2024);
    let frames = corpus();
    let mut iq = Vec::new();
    for mpdu in &frames {
        iq.extend(channel(&modulate(mpdu, SIGNAL_1M, false, fs), fs, 0.84, 20e3, 10.0, &mut rng, 1.0));
    }
    let got = decode_all(fs, &iq, 1 << 16);
    let ok = got.iter().filter(|f| f.frame.fcs_ok == Some(true)).count();
    assert!(ok * 10 >= frames.len() * 8, "only {ok} of {} at -1.5 dB", frames.len());
}
