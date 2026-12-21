//! VDL2 false-accept and yield harness for the demod's recovery paths.
//!
//! Each trial sends random AVLC frames (random addresses, random payload up to
//! 200 bytes) and checks every frame the demod emits against what was sent: a
//! frame that matches none of them is a false accept.
//!
//! * `collide` — two bursts overlapping at a random offset, the second up to
//!   10 dB weaker with a random phase.
//! * `lowsnr` — one burst at 5–11 dB SNR.
//!
//! ```bash
//! cargo run --release -p xng-mode-vdl2 --example vdl2_fa -- collide 20000 50000
//! TS_CHASE=0 cargo run --release -p xng-mode-vdl2 --example vdl2_fa -- lowsnr 20000 50000
//! ```
//!
//! Arguments: scenario, trial count (default 1000), sample rate (default
//! 100 kS/s). `TS_RETIME=0` turns off the timing-shifted retries,
//! `TS_CHASE=0` the paired-symbol Chase; `TS_SHOW=1` prints each false accept.
use num_complex::Complex;
use xng_mode_vdl2::avlc::{encode_address, AddressType};
use xng_mode_vdl2::modulate::burst_iq_shaped;
use xng_mode_vdl2::{demod::Vdl2Demod, interleave};

struct Rng(u64);
impl Rng {
    fn u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f32 {
        (self.u64() as f64 / u64::MAX as f64) as f32
    }
    fn sym(&mut self) -> f32 {
        self.f() * 2.0 - 1.0
    }
}

fn rand_frame(r: &mut Rng) -> Vec<u8> {
    let mut f = Vec::new();
    f.extend(encode_address(AddressType::GroundIcao, (r.u64() & 0xFFFFFF) as u32, false, false));
    f.extend(encode_address(AddressType::Aircraft, (r.u64() & 0xFFFFFF) as u32, true, true));
    f.push(0x03);
    let len = (r.u64() % 200) as usize;
    f.extend((0..len).map(|_| r.u64() as u8));
    f
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let scen = a.get(1).cloned().unwrap_or("collide".into());
    let trials: u64 = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(1000);
    let rate: f64 = a.get(3).and_then(|v| v.parse().ok()).unwrap_or(100_000.0);
    let retime = std::env::var("TS_RETIME").as_deref() != Ok("0");
    let chase = std::env::var("TS_CHASE").as_deref() != Ok("0");
    let rs = interleave::vdl2_rs();
    let taps = xng_dsp::fir::lowpass_taps(10_500.0 / rate, 101);
    let (mut sent, mut good, mut bad) = (0usize, 0usize, 0usize);
    for t in 0..trials {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15u64.wrapping_mul(t + 1) | 1);
        let f1 = rand_frame(&mut r);
        let f2 = rand_frame(&mut r);
        let lead = (0.3 * rate) as usize;
        let b1 = burst_iq_shaped(&[f1.clone()], rate, (r.sym() * 300.0) as f64, 0.5);
        let mut truth = vec![f1];
        let mut iq;
        let k;
        if scen == "collide" {
            let amp2 = 0.5 * 10f32.powf(-r.f() * 10.0 / 20.0);
            let b2 = burst_iq_shaped(&[f2.clone()], rate, (r.sym() * 300.0) as f64, amp2);
            let start2 = (r.f() * b1.len() as f32 * 0.9) as usize;
            let total = (start2 + b2.len()).max(b1.len());
            iq = vec![Complex::new(0.0f32, 0.0); lead + total + lead];
            for (i, s) in b1.iter().enumerate() {
                iq[lead + i] += *s;
            }
            let ph = Complex::from_polar(1.0f32, r.f() * std::f32::consts::TAU);
            for (i, s) in b2.iter().enumerate() {
                iq[lead + start2 + i] += *s * ph;
            }
            truth.push(f2);
            k = 0.03;
        } else {
            iq = vec![Complex::new(0.0f32, 0.0); lead];
            iq.extend(b1);
            iq.extend(vec![Complex::new(0.0f32, 0.0); lead]);
            // ~5..11 dB at the channel rate
            let sig_pow = 0.25f32;
            let snr = 5.0 + r.f() * 6.0;
            k = (sig_pow / 10f32.powf(snr / 10.0) * 1.5).sqrt();
        }
        for s in &mut iq {
            *s += Complex::new(r.sym(), r.sym()) * k;
        }
        let mut filt = Vec::new();
        xng_dsp::fir::Fir::new(taps.clone()).process(&iq, &mut filt);
        let mut d = Vdl2Demod::new(rate);
        d.set_retime(retime);
        d.set_paired_chase(chase);
        sent += truth.len();
        // finish: a pass still waiting at end of input gives way to the
        // burst's remaining passes, whose frames count too.
        let mut bursts = d.process(&filt, &rs);
        bursts.extend(d.finish(&rs));
        for b in bursts {
            for fr in &b.frames {
                let body = &fr.raw[..fr.raw.len() - 2];
                if truth.iter().any(|t| t[..] == *body) {
                    good += 1;
                } else {
                    bad += 1;
                    if std::env::var("TS_SHOW").is_ok() {
                        eprintln!("FA trial={t} len={} rs={}", fr.raw.len(), b.rs_corrected);
                    }
                }
            }
        }
    }
    println!("{scen} rate={rate} trials={trials} sent={sent} good={good} false={bad}");
}
