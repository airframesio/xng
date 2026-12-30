//! Drives a make-believe dongle and works out, from the registers it ends up
//! with, what it would be tuned to.

use rtl2832::{BlogModel, DirectSampleMode, RtlSdr, TunerGain, Usb};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Chip {
    /// (page, address) of the demodulator.
    demod: HashMap<(u16, u16), u8>,
    /// (block, address) of the rest.
    regs: HashMap<(u16, u16), u8>,
    tuner: [u8; 32],
    tuner_i2c: u16,
    /// Register the next tuner or EEPROM read starts at.
    pointer: usize,
    repeater: bool,
}

struct Fake(Arc<Mutex<Chip>>, Option<&'static str>);

impl Usb for Fake {
    fn read_control(&self, value: u16, index: u16, buf: &mut [u8]) -> Result<usize, String> {
        let c = self.0.lock().unwrap();
        match index >> 8 {
            0 => buf[0] = *c.demod.get(&(index & 0xf, value >> 8)).unwrap_or(&0),
            6 if value == c.tuner_i2c => {
                assert!(c.repeater, "tuner read with its bus closed");
                // Reads start at 0 whatever was asked; bits come reversed.
                for (i, b) in buf.iter_mut().enumerate() {
                    let v = match i + c.pointer {
                        0 => 0x69u8.reverse_bits(),
                        2 => 0x40,
                        // The oscillator, running at the strength each chip should.
                        4 => (if c.tuner_i2c == 0x74 { 0x10 } else { 0x20 }) | 5,
                        r => c.tuner[r],
                    };
                    *b = v.reverse_bits();
                }
            }
            6 if value == 0xa0 => buf.fill(0x02),
            6 => return Err("nobody there".into()),
            b => buf[0] = *c.regs.get(&(b, value)).unwrap_or(&0),
        }
        Ok(buf.len())
    }
    fn write_control(&self, value: u16, index: u16, data: &[u8]) -> Result<usize, String> {
        let mut c = self.0.lock().unwrap();
        assert_eq!(index & 0x10, 0x10, "writes set this bit");
        match index >> 8 {
            0 => {
                let (page, addr) = (index & 0xf, value >> 8);
                for (i, b) in data.iter().enumerate() {
                    c.demod.insert((page, addr + i as u16), *b);
                }
                if (page, addr) == (1, 1) {
                    c.repeater = data[0] & 0x08 != 0;
                }
            }
            6 if value == c.tuner_i2c => {
                assert!(c.repeater, "tuner write with its bus closed");
                assert!(data.len() <= 8, "longer than the chip's buffer");
                c.pointer = data[0] as usize;
                for (i, b) in data[1..].iter().enumerate() {
                    let r = c.pointer + i;
                    c.tuner[r] = *b;
                }
            }
            6 if value == 0xa0 => {}
            6 => return Err("nobody there".into()),
            b => {
                c.regs.insert((b, value), *data.last().unwrap());
            }
        }
        Ok(data.len())
    }
    fn strings(&self) -> (Option<String>, Option<String>) {
        (Some("RTLSDRBlog".into()), self.1.map(String::from))
    }
}

fn dongle(tuner_i2c: u16, product: Option<&'static str>) -> (RtlSdr, Arc<Mutex<Chip>>) {
    let chip = Arc::new(Mutex::new(Chip { tuner_i2c, ..Default::default() }));
    let mut d = RtlSdr::new(Box::new(Fake(chip.clone(), product)));
    d.init().unwrap();
    (d, chip)
}

/// The tuner's oscillator less the demodulator's shift: the center frequency.
fn tuned_hz(c: &Chip, xtal: f64) -> f64 {
    let (ni, si) = ((c.tuner[0x14] & 0x3f) as f64, (c.tuner[0x14] >> 6) as f64);
    let sdm = (c.tuner[0x16] as f64 * 256.0 + c.tuner[0x15] as f64) / 65536.0;
    let div = 2f64.powi((c.tuner[0x10] >> 5) as i32 + 1);
    let lo = 2.0 * xtal * (4.0 * ni + si + 13.0 + sdm) / div;
    let d = |a| c.demod[&(1, a)] as i32;
    let shift = ((d(0x19) << 16 | d(0x1a) << 8 | d(0x1b)) << 10) >> 10;
    lo + shift as f64 * 28.8e6 / (1 << 22) as f64
}

#[test]
fn an_r820t_ends_up_on_the_frequency_asked_for() {
    let (mut d, chip) = dongle(0x34, None);
    assert_eq!(d.blog_model(), BlogModel::None);
    for rate in [240_000, 1_200_000, 2_000_000, 2_083_334] {
        d.set_sample_rate(rate).unwrap();
        assert!(d.get_sample_rate().abs_diff(rate) <= 1);
        for hz in [131_600_000, 162_000_000, 406_037_500, 978_000_000, 1_090_000_000, 1_545_100_000] {
            d.set_center_freq(hz).unwrap();
            let got = tuned_hz(&chip.lock().unwrap(), 28.8e6);
            assert!((got - hz as f64).abs() < 1_500.0, "{hz} Hz at {rate}: {got}");
        }
    }
    assert!(!chip.lock().unwrap().repeater, "the tuner's bus is left closed");
}

#[test]
fn a_blog_v4_hears_hf_through_its_upconverter() {
    let (mut d, chip) = dongle(0x74, Some("Blog V4"));
    assert_eq!(d.blog_model(), BlogModel::V4);
    d.set_sample_rate(240_000).unwrap();
    d.set_center_freq(8_936_000).unwrap();
    let c = chip.lock().unwrap();
    let got = tuned_hz(&c, 28.8e6);
    assert!((got - 8_936_000.0 - 28.8e6).abs() < 1_500.0, "{got}");
    assert_eq!(c.regs[&(2, 0x3001)] & 0x20, 0, "the switch is on the upconverter");
}

#[test]
fn direct_sampling_shifts_in_the_demodulator_alone() {
    let (mut d, chip) = dongle(0x34, None);
    d.set_sample_rate(240_000).unwrap();
    d.set_direct_sampling(DirectSampleMode::OnSwap).unwrap();
    d.set_center_freq(8_936_000).unwrap();
    let c = chip.lock().unwrap();
    assert_eq!(c.demod[&(0, 6)], 0x90);
    let v = |a| c.demod[&(1, a)] as i32;
    let shift = ((v(0x19) << 16 | v(0x1a) << 8 | v(0x1b)) << 10) >> 10;
    assert!((shift as f64 * 28.8e6 / (1 << 22) as f64 + 8_936_000.0).abs() < 10.0);
}

#[test]
fn gain_and_antenna_power() {
    let (mut d, chip) = dongle(0x34, None);
    d.set_tuner_gain(TunerGain::Manual(496)).unwrap();
    assert_eq!(chip.lock().unwrap().tuner[5] & 0x1f, 0x1f);
    d.set_tuner_gain(TunerGain::Auto).unwrap();
    assert_eq!(chip.lock().unwrap().tuner[5] & 0x10, 0);
    d.set_bias_tee(true).unwrap();
    assert_eq!(chip.lock().unwrap().regs[&(2, 0x3001)] & 1, 1);
    d.set_bias_tee(false).unwrap();
    assert_eq!(chip.lock().unwrap().regs[&(2, 0x3001)] & 1, 0);
}

#[test]
fn a_dongle_with_another_tuner_is_refused() {
    let chip = Arc::new(Mutex::new(Chip { tuner_i2c: 0x11, ..Default::default() }));
    let e = RtlSdr::new(Box::new(Fake(chip, None))).init().unwrap_err();
    assert!(e.contains("tuner"), "{e}");
}
