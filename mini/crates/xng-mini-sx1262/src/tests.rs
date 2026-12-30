//! The driver against a model of the chip that answers over SPI.

use super::*;
use std::{cell::RefCell, collections::HashMap, convert::Infallible, rc::Rc};

#[derive(Default)]
struct Chip {
    regs: HashMap<u16, u8>,
    log: Vec<Vec<u8>>,
    irq: u16,
    errors: u16,
    fifo: Vec<u8>,
    status: [u8; 3],
    /// Set: the board has a crystal, so starting it as a TCXO fails.
    crystal: bool,
    /// Nothing on the bus: MISO floats high.
    absent: bool,
    busy: bool,
}

impl Chip {
    fn transfer(&mut self, w: &[u8], r: &mut [u8]) {
        if self.absent {
            return r.fill(0xFF);
        }
        let addr = |w: &[u8]| u16::from_be_bytes([w[1], w[2]]);
        match w[0] {
            op::WRITE_REGISTER => (0..).zip(&w[3..]).for_each(|(i, b)| { self.regs.insert(addr(w) + i, *b); }),
            op::READ_REGISTER => r[0] = *self.regs.get(&addr(w)).unwrap_or(&0),
            op::GET_IRQ => r.copy_from_slice(&self.irq.to_be_bytes()),
            op::CLEAR_IRQ => self.irq &= !u16::from_be_bytes([w[1], w[2]]),
            op::GET_ERRORS => r.copy_from_slice(&self.errors.to_be_bytes()),
            op::CLEAR_ERRORS => self.errors = 0,
            op::CALIBRATE if self.crystal && self.log.last().is_some_and(|c| c[0] == op::CLEAR_ERRORS)
                && self.log.iter().rev().nth(1).is_some_and(|c| c[0] == op::SET_DIO3_TCXO) => self.errors = ERROR_XOSC_START,
            op::GET_RX_BUFFER_STATUS => r.copy_from_slice(&[self.fifo.len() as u8, 0x80]),
            op::READ_BUFFER => {
                assert_eq!(w[1], 0x80);
                r.copy_from_slice(&self.fifo);
            }
            op::GET_PACKET_STATUS => r.copy_from_slice(&self.status),
            _ => {}
        }
        self.log.push(w.to_vec());
    }
}

#[derive(Clone)]
struct Bus(Rc<RefCell<Chip>>);
impl embedded_hal::spi::ErrorType for Bus {
    type Error = Infallible;
}
impl SpiDevice for Bus {
    fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), Infallible> {
        let mut w = Vec::new();
        for o in ops.iter() {
            if let Operation::Write(b) = o {
                w.extend_from_slice(b);
            }
        }
        match ops.last_mut() {
            Some(Operation::Read(r)) => self.0.borrow_mut().transfer(&w, r),
            _ => self.0.borrow_mut().transfer(&w, &mut []),
        }
        Ok(())
    }
}
impl embedded_hal::digital::ErrorType for Bus {
    type Error = Infallible;
}
impl OutputPin for Bus {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().regs.clear();
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}
impl InputPin for Bus {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.borrow().busy)
    }
    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(!self.0.borrow().busy)
    }
}
struct NoDelay;
impl DelayNs for NoDelay {
    fn delay_ns(&mut self, _: u32) {}
}

fn radio(chip: Chip) -> (Rc<RefCell<Chip>>, Sx1262<Bus, Bus, Bus, NoDelay>) {
    let c = Rc::new(RefCell::new(chip));
    let b = Bus(c.clone());
    (c, Sx1262::new(b.clone(), b.clone(), b, NoDelay))
}

fn sent(c: &RefCell<Chip>, opcode: u8) -> Vec<u8> {
    c.borrow().log.iter().rev().find(|w| w[0] == opcode).unwrap_or_else(|| panic!("no {opcode:#x}")).clone()
}

#[test]
fn listens_for_fanet_in_europe_and_the_americas() {
    let (c, mut r) = radio(Chip::default());
    r.listen(&Config::Lora(LoraConfig::FANET_EU)).unwrap();
    // 868.2 MHz * 2^25 / 32 MHz = 0x36433333.
    assert_eq!(sent(&c, op::SET_FREQUENCY), [0x86, 0x36, 0x43, 0x33, 0x33]);
    assert_eq!(sent(&c, op::CALIBRATE_IMAGE), [0x98, 0xD7, 0xDB]);
    assert_eq!(sent(&c, op::SET_MODULATION), [0x8B, 7, 5, 1, 0]);
    assert_eq!(sent(&c, op::SET_PACKET_PARAMS), [0x8C, 0, 12, 0, 255, 1, 0]);
    // The value xng's FANET notes give for SX126x radios.
    assert_eq!([c.borrow().regs[&0x0740], c.borrow().regs[&0x0741]], [0xF4, 0x14]);
    assert_eq!(c.borrow().regs[&0x0736] & 4, 4);
    assert_eq!(c.borrow().log.last().unwrap(), &[0x82, 0xFF, 0xFF, 0xFF]);

    r.listen(&Config::Lora(LoraConfig::FANET_US)).unwrap();
    assert_eq!(sent(&c, op::SET_FREQUENCY), [0x86, 0x39, 0x8C, 0xCC, 0xCC]);
    assert_eq!(sent(&c, op::CALIBRATE_IMAGE), [0x98, 0xE1, 0xE9]);
    assert_eq!(sent(&c, op::SET_MODULATION), [0x8B, 7, 6, 1, 0]);
}

#[test]
fn falls_back_to_a_crystal() {
    let (c, mut r) = radio(Chip { crystal: true, ..Default::default() });
    r.listen(&Config::Lora(LoraConfig::FANET_EU)).unwrap();
    let tcxo = c.borrow().log.iter().filter(|w| w[0] == op::SET_DIO3_TCXO).count();
    let calibrations = c.borrow().log.iter().filter(|w| w[0] == op::CALIBRATE).count();
    assert_eq!((tcxo, calibrations), (1, 2));
}

#[test]
fn reads_a_packet_once() {
    let (c, mut r) = radio(Chip::default());
    r.listen(&Config::Lora(LoraConfig::FANET_EU)).unwrap();
    let mut buf = [0; 255];
    assert_eq!(r.poll(&mut buf), Ok(None));
    {
        let mut c = c.borrow_mut();
        c.fifo = vec![0x41, 0x11, 0xCE, 0x03];
        c.status = [194, 30, 194];
        c.regs.insert(reg::LORA_HEADER_CRC, 1 << 4);
        c.irq = IRQ_RX_DONE;
    }
    assert_eq!(r.poll(&mut buf), Ok(Some(Packet { len: 4, rssi_dbm: -97, snr_db: Some(7.5) })));
    assert_eq!(buf[..4], [0x41, 0x11, 0xCE, 0x03]);
    assert_eq!(r.poll(&mut buf), Ok(None));
    assert_eq!(r.bad_packets, 0);
}

#[test]
fn drops_bad_packets_and_packets_without_a_crc() {
    let (c, mut r) = radio(Chip::default());
    let mut buf = [0; 255];
    for (irq, header_crc) in [(IRQ_RX_DONE | IRQ_CRC_ERROR, 16), (IRQ_HEADER_ERROR, 16), (IRQ_RX_DONE, 0)] {
        c.borrow_mut().irq = irq;
        c.borrow_mut().regs.insert(reg::LORA_HEADER_CRC, header_crc);
        assert_eq!(r.poll(&mut buf), Ok(None));
        assert_eq!(c.borrow().irq, 0);
    }
    assert_eq!(r.bad_packets, 3);
}

#[test]
fn says_what_is_wrong_with_the_wiring() {
    let (_, mut r) = radio(Chip { absent: true, ..Default::default() });
    assert_eq!(r.listen(&Config::Lora(LoraConfig::FANET_EU)), Err(Error::NotFound));
    let (_, mut r) = radio(Chip { busy: true, ..Default::default() });
    assert_eq!(r.listen(&Config::Lora(LoraConfig::FANET_EU)), Err(Error::Busy));
}

#[test]
fn slow_channels_use_the_low_data_rate_setting() {
    let (c, mut r) = radio(Chip::default());
    // (spreading factor, bandwidth, its code, setting): 8.2 ms, 16.4 ms and
    // 4.1 ms per symbol.
    for (sf, bandwidth, code, on) in
        [(11, Bandwidth::Khz250, 5, 0), (11, Bandwidth::Khz125, 4, 1), (12, Bandwidth::Khz125, 4, 1), (8, Bandwidth::Khz62, 3, 0)]
    {
        r.listen(&Config::Lora(LoraConfig { spreading_factor: sf, bandwidth, ..LoraConfig::FANET_US })).unwrap();
        assert_eq!(sent(&c, op::SET_MODULATION), [0x8B, sf, code, 1, on]);
    }
}

#[test]
fn receives_gfsk_packets_of_a_fixed_length() {
    let (c, mut r) = radio(Chip::default());
    let config = FskConfig {
        frequency_hz: 868_200_000,
        bit_rate: 100_000,
        deviation_hz: 50_000,
        filter: FskFilter::Khz234,
        preamble: true,
        sync_word: &[0x99, 0x95, 0xA6],
        payload_len: 50,
    };
    r.listen(&Config::Fsk(config)).unwrap();
    assert_eq!(sent(&c, op::SET_PACKET_TYPE), [0x8A, 0]);
    // 32 * 32 MHz / 100 kbit/s = 10240; 50 kHz * 2^25 / 32 MHz = 52428.
    assert_eq!(sent(&c, op::SET_MODULATION), [0x8B, 0, 0x28, 0, 9, 0x0A, 0, 0xCC, 0xCC]);
    assert_eq!(sent(&c, op::SET_PACKET_PARAMS), [0x8C, 0, 32, 4, 24, 0, 0, 50, 1, 0]);
    assert_eq!([0x06C0, 0x06C1, 0x06C2].map(|a| c.borrow().regs[&a]), [0x99, 0x95, 0xA6]);
    {
        let mut c = c.borrow_mut();
        c.fifo = vec![1, 2];
        c.status = [0, 180, 200];
        c.irq = IRQ_RX_DONE;
    }
    assert_eq!(r.poll(&mut [0; 255]), Ok(Some(Packet { len: 2, rssi_dbm: -90, snr_db: None })));
}

#[test]
fn slow_gfsk_without_a_preamble() {
    let (c, mut r) = radio(Chip::default());
    let config = FskConfig {
        frequency_hz: 161_975_000,
        bit_rate: 512,
        deviation_hz: 2_400,
        filter: FskFilter::Khz19,
        preamble: false,
        sync_word: &[0x33, 0x33],
        payload_len: 64,
    };
    r.listen(&Config::Fsk(config)).unwrap();
    // 32 * 32 MHz / 512 bit/s = 2,000,000; 2.4 kHz * 2^25 / 32 MHz = 2516.
    assert_eq!(sent(&c, op::SET_MODULATION), [0x8B, 0x1E, 0x84, 0x80, 9, 0x1D, 0, 0x09, 0xD4]);
    assert_eq!(sent(&c, op::SET_PACKET_PARAMS), [0x8C, 0, 32, 0, 16, 0, 0, 64, 1, 0]);
}
