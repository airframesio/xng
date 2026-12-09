//! Sensitivity sweep of the full AIS channel decoder (`cargo run --release
//! -p xng-mode-ais --example sweep`; TRIALS=n per point): GMSK bursts with
//! random carrier offset (±1000 Hz), fractional timing and phase in
//! AWGN at 96 kS/s through the channel DDC; SNR is signal power over
//! the noise in a 9.6 kHz bandwidth (≈ Eb/N0).
use num_complex::Complex;
use xng_mode_ais::modulate::burst_iq_gmsk;
use xng_mode_ais::nmea::payload_to_bits;
use xng_mode_ais::AisChannelDecoder;

fn main() {
    let payloads = [
        "177KQJ5000G?tO`K>RA1wUbN0TKH",
        "403OtVQuJe@VEoCkkTEpHD?02@<J",
        "B52K>;h00Fc>jpUlNV@ikwpUoP06",
    ];
    let trials: u64 = std::env::var("TRIALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    // SWEEP_VERBOSE=1 lists every trial on stderr (to diff two builds).
    let verbose = std::env::var("SWEEP_VERBOSE").is_ok();
    // SWEEP_ONLY=snr,trial decodes just that trial (same noise as in the full run).
    let only: Option<(f64, u64)> = std::env::var("SWEEP_ONLY").ok().and_then(|v| {
        let (a, b) = v.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    println!("snr_dB  ok/{}", trials);
    for snr_db in [2.0f64, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 10.0] {
        let mut ok = 0;
        for t in 0..trials {
            let p = payloads[(t as usize) % payloads.len()];
            let bits = payload_to_bits(p);
            let want = (8..38).fold(0u32, |v, i| (v << 1) | bits[i] as u32);
            let cfo = (rnd() * 2.0 - 1.0) * 1000.0;
            // Signal power 1 (amplitude 1). Noise per complex sample sized
            // so that SNR is measured in the 9.6 kHz bit bandwidth.
            let n0 = 10f64.powf(-snr_db / 10.0) * 96_000.0 / 9_600.0;
            let sigma = (n0 / 2.0).sqrt() as f32;
            // Fractional timing: synthesize at 10x and pick an offset.
            let burst = burst_iq_gmsk(&bits, 96_000.0, cfo + 25_000.0, 1.0);
            let ph = Complex::from_polar(1.0f32, (rnd() * std::f64::consts::TAU) as f32);
            let lead = 9600 + (rnd() * 10.0) as usize;
            let mut iq = vec![Complex::new(0.0f32, 0.0); lead + burst.len() + 8000];
            for (k, v) in burst.iter().enumerate() {
                iq[lead + k] = v * ph;
            }
            let mut g = || {
                let u1 = rnd().max(1e-12);
                let u2 = rnd();
                ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32
            };
            for v in &mut iq {
                *v += Complex::new(g() * sigma, g() * sigma);
            }
            if only.is_some_and(|o| o != (snr_db, t)) {
                continue;
            }
            let mut dec = AisChannelDecoder::new(96_000.0, 25_000.0, 162_025_000).unwrap();
            dec.set_max_effort(std::env::var("AIS_LIVE").is_err());
            let mut found = false;
            for c in iq.chunks(960) {
                if dec.process(c).iter().any(|(f, _)| f.mmsi == want) {
                    found = true;
                }
            }
            if verbose {
                eprintln!("{snr_db} {t} {}", found as u8);
            }
            ok += found as u32;
        }
        println!("{snr_db:>5.1}   {ok:>3}");
    }
}
