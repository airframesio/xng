//! Timing retry: a burst that fails under DF-DD + plain fallback is retried
//! at slightly shifted symbol timings (`RETIME_SHIFTS`). Near the decode
//! threshold (both 0 Hz and +500 Hz CFO), retries must decode clearly more
//! bursts than without retries and never lose one.
use num_complex::Complex;
use xng_mode_vdl2::avlc::{self, encode_address, AddressType};
use xng_mode_vdl2::modulate::burst_iq_shaped;
use xng_mode_vdl2::{demod::Vdl2Demod, interleave};

const RATE: f64 = 50_000.0;
const OS: usize = 8;

fn run_cfo_case(cfo_hz: f64, snr_db: f32, trials: u64) -> (u32, u32, u32) {
    let mut f = Vec::new();
    f.extend(encode_address(
        AddressType::GroundIcao,
        0x10A234,
        false,
        false,
    ));
    f.extend(encode_address(AddressType::Aircraft, 0x800F5C, true, true));
    f.push(0x01);
    f.extend((0..120usize).map(|i| (i * 37 + 11) as u8));
    let frames = vec![f];
    let truth = avlc::build(&frames);
    let hi = burst_iq_shaped(&frames, RATE * OS as f64, cfo_hz, 0.5);
    let sig_pow: f32 = hi.iter().map(|c| c.norm_sqr()).sum::<f32>() / hi.len() as f32;
    let rs = interleave::vdl2_rs();
    let taps = xng_dsp::fir::lowpass_taps(10_500.0 / RATE, 101);
    let u = (sig_pow / 10f32.powf(snr_db / 10.0) * 1.5).sqrt();
    let (mut off, mut on, mut lost) = (0, 0, 0);
    for trial in 0..trials {
        let mut seed =
            0x9e37_79b9_7f4a_7c15u64.wrapping_mul(trial + 1 + cfo_hz.abs() as u64) | 1;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let phase = (rnd() % OS as u64) as usize;
        let mut iq = vec![Complex::new(0.0f32, 0.0); 15_000];
        iq.extend(hi.iter().skip(phase).step_by(OS).copied());
        iq.extend(vec![Complex::new(0.0f32, 0.0); 10_000]);
        let mut unit = || (rnd() as f32 / u64::MAX as f32) * 2.0 - 1.0;
        for s in &mut iq {
            *s += Complex::new(unit() * u, unit() * u);
        }
        let mut filt = Vec::new();
        xng_dsp::fir::Fir::new(taps.clone()).process(&iq, &mut filt);
        let mut got = [false; 2];
        for (i, retime) in [false, true].into_iter().enumerate() {
            let mut demod = Vdl2Demod::new(RATE);
            demod.set_retime(retime);
            demod.set_paired_chase(false);
            got[i] = demod.process(&filt, &rs).iter().any(|b| b.bits == truth);
        }
        off += got[0] as u32;
        on += got[1] as u32;
        lost += (got[0] && !got[1]) as u32;
    }
    (off, on, lost)
}

#[test]
fn retry_gains_near_threshold_and_never_loses() {
    for cfo_hz in [0.0, 500.0] {
        let (off, on, lost) = run_cfo_case(cfo_hz, 10.0, 60);
        assert_eq!(lost, 0, "cfo={cfo_hz}: retry lost a burst that off decoded");
        assert!(
            on >= off + 6,
            "cfo={cfo_hz}: retry decoded {on}/60 vs off {off}/60: expected a clear gain"
        );
    }
}

#[test]
fn paired_chase_gains_on_top_of_retime_and_never_loses() {
    let mut f = Vec::new();
    f.extend(encode_address(
        AddressType::GroundIcao,
        0x10A234,
        false,
        false,
    ));
    f.extend(encode_address(AddressType::Aircraft, 0x800F5C, true, true));
    f.push(0x01);
    f.extend((0..32usize).map(|i| (i * 37 + 11) as u8));
    let frames = vec![f];
    let truth = avlc::build(&frames);
    let hi = burst_iq_shaped(&frames, RATE * OS as f64, 250.0, 0.5);
    let sig_pow: f32 = hi.iter().map(|c| c.norm_sqr()).sum::<f32>() / hi.len() as f32;
    let rs = interleave::vdl2_rs();
    let taps = xng_dsp::fir::lowpass_taps(10_500.0 / RATE, 101);
    let u = (sig_pow / 10f32.powf(0.9) * 1.5).sqrt(); // 9.0 dB
    let (mut off, mut on, mut lost, mut wrong) = (0u32, 0u32, 0u32, 0usize);
    for trial in 0..80u64 {
        let mut seed = 0x517c_c1b7_2722_0a95u64.wrapping_mul(trial + 1) | 1;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let phase = (rnd() % OS as u64) as usize;
        let mut iq = vec![Complex::new(0.0f32, 0.0); 15_000];
        iq.extend(hi.iter().skip(phase).step_by(OS).copied());
        iq.extend(vec![Complex::new(0.0f32, 0.0); 10_000]);
        let mut unit = || (rnd() as f32 / u64::MAX as f32) * 2.0 - 1.0;
        for s in &mut iq {
            *s += Complex::new(unit() * u, unit() * u);
        }
        let mut filt = Vec::new();
        xng_dsp::fir::Fir::new(taps.clone()).process(&iq, &mut filt);
        let mut got = [false; 2];
        for (i, chase) in [false, true].into_iter().enumerate() {
            let mut demod = Vdl2Demod::new(RATE);
            demod.set_retime(true);
            demod.set_paired_chase(chase);
            let bursts = demod.process(&filt, &rs);
            got[i] = bursts.iter().any(|b| b.bits == truth);
            wrong += bursts.iter().filter(|b| b.bits != truth).count();
        }
        off += got[0] as u32;
        on += got[1] as u32;
        lost += (got[0] && !got[1]) as u32;
    }
    assert_eq!(wrong, 0, "paired chase emitted a false burst");
    assert_eq!(lost, 0, "paired chase lost a burst that retime decoded");
    assert!(
        on >= off + 3,
        "paired chase decoded {on}/80 vs retime-only {off}/80: expected a clear gain"
    );
}
