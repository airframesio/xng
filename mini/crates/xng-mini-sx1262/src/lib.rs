//! A receive-only LoRa and GFSK driver for the Semtech SX1262 (also SX1261 and
//! SX1268, which share the receiver), over embedded-hal 1.0.
//!
//! It listens on one channel continuously and is polled over SPI, so DIO1
//! need not be wired. It never transmits.
//!
//! Commands, registers and their encodings follow Semtech's datasheet
//! (DS.SX1261-2) and were checked against Semtech's own driver
//! (`Lora-net/sx126x_driver`, BSD-3-Clause); no code was copied.
//!
//! A board needs the reset and busy lines, the radio's DIO2 driving its RF
//! switch, and either a crystal or a 1.8 V TCXO powered from DIO3. The driver
//! finds out which of the two it has.

#![cfg_attr(not(test), no_std)]

use embedded_hal::delay::DelayNs;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal::spi::{Operation, SpiDevice};

mod op {
    pub const CLEAR_IRQ: u8 = 0x02;
    pub const CLEAR_ERRORS: u8 = 0x07;
    pub const SET_IRQ_PARAMS: u8 = 0x08;
    pub const WRITE_REGISTER: u8 = 0x0D;
    pub const GET_IRQ: u8 = 0x12;
    pub const GET_RX_BUFFER_STATUS: u8 = 0x13;
    pub const GET_PACKET_STATUS: u8 = 0x14;
    pub const GET_ERRORS: u8 = 0x17;
    pub const READ_REGISTER: u8 = 0x1D;
    pub const READ_BUFFER: u8 = 0x1E;
    pub const SET_STANDBY: u8 = 0x80;
    pub const SET_RX: u8 = 0x82;
    pub const SET_FREQUENCY: u8 = 0x86;
    pub const CALIBRATE: u8 = 0x89;
    pub const SET_PACKET_TYPE: u8 = 0x8A;
    pub const SET_MODULATION: u8 = 0x8B;
    pub const SET_PACKET_PARAMS: u8 = 0x8C;
    pub const SET_BUFFER_BASE: u8 = 0x8F;
    pub const SET_REGULATOR: u8 = 0x96;
    pub const SET_DIO3_TCXO: u8 = 0x97;
    pub const CALIBRATE_IMAGE: u8 = 0x98;
    pub const SET_DIO2_RF_SWITCH: u8 = 0x9D;
}

mod reg {
    /// First of eight bytes.
    pub const FSK_SYNC_WORD: u16 = 0x06C0;
    pub const IQ_POLARITY: u16 = 0x0736;
    pub const LORA_SYNC_WORD: u16 = 0x0740;
    /// Bit 4: the received header announced a payload CRC.
    pub const LORA_HEADER_CRC: u16 = 0x076B;
    pub const RX_GAIN: u16 = 0x08AC;
}

const IRQ_RX_DONE: u16 = 1 << 1;
const IRQ_HEADER_ERROR: u16 = 1 << 5;
const IRQ_CRC_ERROR: u16 = 1 << 6;
const ERROR_XOSC_START: u16 = 1 << 5;
const NOP: u8 = 0;
/// The slowest thing the driver waits for is a full calibration (3.5 ms) and
/// the TCXO's start-up.
const BUSY_TIMEOUT_US: u32 = 100_000;

/// LoRa bandwidth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bandwidth {
    Khz62 = 3,
    Khz125 = 4,
    Khz250 = 5,
    Khz500 = 6,
}

impl Bandwidth {
    pub const fn hz(self) -> u32 {
        match self {
            Self::Khz62 => 62_500,
            Self::Khz125 => 125_000,
            Self::Khz250 => 250_000,
            Self::Khz500 => 500_000,
        }
    }
}

/// What to listen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Config {
    Lora(LoraConfig),
    Fsk(FskConfig),
}

impl Config {
    pub const fn frequency_hz(&self) -> u32 {
        match self {
            Self::Lora(c) => c.frequency_hz,
            Self::Fsk(c) => c.frequency_hz,
        }
    }
}

/// GFSK packets of a fixed length behind a sync word. The chip checks nothing
/// else: the caller gets every such packet and has to verify it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FskConfig {
    pub frequency_hz: u32,
    pub bit_rate: u32,
    /// To one side of the carrier.
    pub deviation_hz: u32,
    pub filter: FskFilter,
    /// The transmission starts with alternating bits: wait for eight of them
    /// before looking for the sync word. Fewer false starts, but nothing is
    /// heard when the bits before the sync word are others.
    pub preamble: bool,
    /// 1 to 8 bytes.
    pub sync_word: &'static [u8],
    /// Bytes to take after the sync word. The radio hears nothing else until
    /// it has them all.
    pub payload_len: u8,
}

/// Receiver bandwidth for GFSK, both sides together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FskFilter {
    Khz19 = 0x1D,
    Khz234 = 0x0A,
    Khz312 = 0x19,
}

/// A LoRa channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoraConfig {
    pub frequency_hz: u32,
    /// 7 to 12.
    pub spreading_factor: u8,
    pub bandwidth: Bandwidth,
    /// Sync word in the one-byte SX127x notation.
    pub sync_word: u8,
    /// Longest preamble to expect, symbols.
    pub preamble_symbols: u16,
}

impl LoraConfig {
    /// FANET in Europe: 868.2 MHz, 250 kHz.
    pub const FANET_EU: Self = Self {
        frequency_hz: 868_200_000,
        spreading_factor: 7,
        bandwidth: Bandwidth::Khz250,
        sync_word: 0xF1,
        preamble_symbols: 12,
    };
    /// FANET in the Americas and Oceania: 920.8 MHz, 500 kHz.
    pub const FANET_US: Self = Self { frequency_hz: 920_800_000, bandwidth: Bandwidth::Khz500, ..Self::FANET_EU };

    /// Transmitters turn on the low data rate setting when a symbol lasts
    /// 16.38 ms or longer, and the receiver must match.
    const fn low_data_rate(&self) -> bool {
        (1_000_000u64 << self.spreading_factor) / self.bandwidth.hz() as u64 >= 16_380
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<S> {
    Spi(S),
    /// The reset or busy line failed.
    Pin,
    /// The busy line never fell: no radio, or a wiring fault.
    Busy,
    /// Something answers, but not like an SX126x.
    NotFound,
    /// The oscillator starts neither as a TCXO nor as a crystal.
    Oscillator,
}

/// One received packet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Packet {
    /// Bytes of the caller's buffer it fills.
    pub len: usize,
    pub rssi_dbm: i16,
    /// LoRa only.
    pub snr_db: Option<f32>,
}

pub struct Sx1262<SPI, RST, BUSY, D> {
    spi: SPI,
    reset: RST,
    busy: BUSY,
    delay: D,
    /// Listening for GFSK, not LoRa.
    fsk: bool,
    /// Packets dropped for a bad header or payload CRC, or for having no CRC.
    pub bad_packets: u32,
}

impl<SPI: SpiDevice, RST: OutputPin, BUSY: InputPin, D: DelayNs> Sx1262<SPI, RST, BUSY, D> {
    pub fn new(spi: SPI, reset: RST, busy: BUSY, delay: D) -> Self {
        Self { spi, reset, busy, delay, fsk: false, bad_packets: 0 }
    }

    /// Reset the radio and start listening. Call it again to change channel
    /// or to recover from an error.
    pub fn listen(&mut self, c: &Config) -> Result<(), Error<SPI::Error>> {
        if !self.start(true)? && !self.start(false)? {
            return Err(Error::Oscillator);
        }
        self.command(&[op::SET_REGULATOR, 1])?; // DC-DC
        self.command(&[op::SET_DIO2_RF_SWITCH, 1])?;
        self.fsk = matches!(c, Config::Fsk(_));
        self.command(&[op::SET_PACKET_TYPE, !self.fsk as u8])?;
        let hz = c.frequency_hz();
        let mut f = [op::SET_FREQUENCY, 0, 0, 0, 0];
        f[1..].copy_from_slice(&steps(hz).to_be_bytes());
        self.command(&f)?;
        let (lo, hi) = image_band(hz);
        self.command(&[op::CALIBRATE_IMAGE, lo, hi])?;
        self.command(&[op::SET_BUFFER_BASE, 0, 0])?;
        match c {
            Config::Lora(c) => self.set_lora(c)?,
            Config::Fsk(c) => self.set_fsk(c)?,
        }
        self.write_register(reg::RX_GAIN, &[0x96])?; // boosted
        let [i1, i0] = (IRQ_RX_DONE | IRQ_HEADER_ERROR | IRQ_CRC_ERROR).to_be_bytes();
        self.command(&[op::SET_IRQ_PARAMS, i1, i0, 0, 0, 0, 0, 0, 0])?;
        self.command(&[op::CLEAR_IRQ, 0xFF, 0xFF])?;
        self.command(&[op::SET_RX, 0xFF, 0xFF, 0xFF]) // continuously
    }

    fn set_lora(&mut self, c: &LoraConfig) -> Result<(), Error<SPI::Error>> {
        // The coding rate is read from each packet's header; 4/5 here.
        self.command(&[op::SET_MODULATION, c.spreading_factor, c.bandwidth as u8, 1, c.low_data_rate() as u8])?;
        let [p1, p0] = c.preamble_symbols.to_be_bytes();
        // Explicit header, up to 255 bytes, CRC on, standard IQ.
        self.command(&[op::SET_PACKET_PARAMS, p1, p0, 0, 255, 1, 0])?;
        // Datasheet 15.4: this bit must be set for standard IQ.
        let iq = self.read_register(reg::IQ_POLARITY)?;
        self.write_register(reg::IQ_POLARITY, &[iq | 1 << 2])?;
        let s = c.sync_word;
        self.write_register(reg::LORA_SYNC_WORD, &[s & 0xF0 | 4, s << 4 | 4])
    }

    fn set_fsk(&mut self, c: &FskConfig) -> Result<(), Error<SPI::Error>> {
        let [_, r2, r1, r0] = (32 * 32_000_000 / c.bit_rate).to_be_bytes();
        let [_, d2, d1, d0] = steps(c.deviation_hz).to_be_bytes();
        // The pulse shape (Gaussian, BT 0.5) matters only to a transmitter.
        self.command(&[op::SET_MODULATION, r2, r1, r0, 0x09, c.filter as u8, d2, d1, d0])?;
        // Preamble length (transmitters only) and how much of it to wait for
        // (4: 8 bits); no address, fixed length, no CRC, no whitening.
        let sync_bits = c.sync_word.len() as u8 * 8;
        self.command(&[op::SET_PACKET_PARAMS, 0, 32, 4 * c.preamble as u8, sync_bits, 0, 0, c.payload_len, 1, 0])?;
        self.write_register(reg::FSK_SYNC_WORD, c.sync_word)
    }

    /// Fetch a packet if one has arrived whole. Poll at least as often as
    /// packets can follow each other; an unread one is overwritten.
    pub fn poll(&mut self, buf: &mut [u8; 255]) -> Result<Option<Packet>, Error<SPI::Error>> {
        let mut b = [0; 2];
        self.query(&[op::GET_IRQ, NOP], &mut b)?;
        let irq = u16::from_be_bytes(b);
        if irq & (IRQ_RX_DONE | IRQ_HEADER_ERROR | IRQ_CRC_ERROR) == 0 {
            return Ok(None);
        }
        self.command(&[op::CLEAR_IRQ, b[0], b[1]])?;
        // For LoRa, the chip checks a CRC only when the packet says it has one.
        if irq & IRQ_RX_DONE == 0
            || irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0
            || !self.fsk && self.read_register(reg::LORA_HEADER_CRC)? & 1 << 4 == 0
        {
            self.bad_packets = self.bad_packets.wrapping_add(1);
            return Ok(None);
        }
        let mut b = [0; 2];
        self.query(&[op::GET_RX_BUFFER_STATUS, NOP], &mut b)?;
        let (len, start) = (b[0] as usize, b[1]);
        self.query(&[op::READ_BUFFER, start, NOP], &mut buf[..len])?;
        let mut s = [0; 3];
        self.query(&[op::GET_PACKET_STATUS, NOP], &mut s)?;
        // LoRa: RSSI and SNR of the packet. GFSK: status, then RSSI at the
        // sync word.
        let (rssi, snr_db) = if self.fsk { (s[1], None) } else { (s[0], Some(s[1] as i8 as f32 / 4.0)) };
        Ok(Some(Packet { len, rssi_dbm: -(rssi as i16) / 2, snr_db }))
    }

    /// Reset and calibrate with one kind of oscillator. False when that
    /// oscillator does not start.
    fn start(&mut self, tcxo: bool) -> Result<bool, Error<SPI::Error>> {
        self.reset.set_low().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(1);
        self.reset.set_high().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(5);
        self.command(&[op::SET_STANDBY, 0])?; // on the RC oscillator
        for probe in [[0xA5, 0x5A], [0x14, 0x24]] {
            self.write_register(reg::LORA_SYNC_WORD, &probe)?;
            if [self.read_register(reg::LORA_SYNC_WORD)?, self.read_register(reg::LORA_SYNC_WORD + 1)?] != probe {
                return Err(Error::NotFound);
            }
        }
        if tcxo {
            // 1.8 V, ready within 5 ms (320 steps of 15.625 us).
            self.command(&[op::SET_DIO3_TCXO, 2, 0, 1, 64])?;
        }
        self.command(&[op::CLEAR_ERRORS, 0, 0])?;
        self.command(&[op::CALIBRATE, 0x7F])?;
        let mut b = [0; 2];
        self.query(&[op::GET_ERRORS, NOP], &mut b)?;
        Ok(u16::from_be_bytes(b) & ERROR_XOSC_START == 0)
    }

    fn wait_ready(&mut self) -> Result<(), Error<SPI::Error>> {
        for _ in 0..BUSY_TIMEOUT_US / 10 {
            if self.busy.is_low().map_err(|_| Error::Pin)? {
                return Ok(());
            }
            self.delay.delay_us(10);
        }
        Err(Error::Busy)
    }

    fn command(&mut self, bytes: &[u8]) -> Result<(), Error<SPI::Error>> {
        self.wait_ready()?;
        self.spi.write(bytes).map_err(Error::Spi)?;
        // Busy rises up to 600 ns after the transfer ends.
        self.delay.delay_us(1);
        Ok(())
    }

    fn query(&mut self, bytes: &[u8], out: &mut [u8]) -> Result<(), Error<SPI::Error>> {
        self.wait_ready()?;
        self.spi.transaction(&mut [Operation::Write(bytes), Operation::Read(out)]).map_err(Error::Spi)?;
        self.delay.delay_us(1);
        Ok(())
    }

    fn write_register(&mut self, addr: u16, data: &[u8]) -> Result<(), Error<SPI::Error>> {
        let [a1, a0] = addr.to_be_bytes();
        self.wait_ready()?;
        self.spi
            .transaction(&mut [Operation::Write(&[op::WRITE_REGISTER, a1, a0]), Operation::Write(data)])
            .map_err(Error::Spi)?;
        self.delay.delay_us(1);
        Ok(())
    }

    fn read_register(&mut self, addr: u16) -> Result<u8, Error<SPI::Error>> {
        let [a1, a0] = addr.to_be_bytes();
        let mut b = [0];
        self.query(&[op::READ_REGISTER, a1, a0, NOP], &mut b)?;
        Ok(b[0])
    }
}

/// A frequency in the chip's steps of 32 MHz / 2^25.
const fn steps(hz: u32) -> u32 {
    (((hz as u64) << 25) / 32_000_000) as u32
}

/// Image calibration band for a carrier, from the datasheet's table.
fn image_band(hz: u32) -> (u8, u8) {
    match hz / 1_000_000 {
        900.. => (0xE1, 0xE9),
        850.. => (0xD7, 0xDB),
        770.. => (0xC1, 0xC5),
        460.. => (0x75, 0x81),
        _ => (0x6B, 0x6F),
    }
}

#[cfg(test)]
mod tests;
