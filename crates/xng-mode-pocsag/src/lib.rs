//! Native POCSAG (CCIR Radiopaging Code No.1 / ITU-R M.584-2) decode core for
//! xng.
//!
//! POCSAG is the dominant one-way radio-paging protocol: binary FSK at
//! 512 / 1200 / 2400 baud with ~±4.5 kHz deviation, carrying the CCIR
//! Radiopaging Code No.1 (ITU-R Recommendation M.584-2, Annex 1). A
//! transmission is a long alternating preamble (≥576 bits), then one or more
//! **batches**; each batch is a 32-bit frame-sync codeword (`0x7CD215D8`)
//! followed by 8 frames of 2 codewords each. Every 32-bit codeword is a flag
//! bit + 20 information bits + BCH(31,21,2) check bits + an even-parity bit.
//!
//! This crate splits cleanly into:
//!
//! - [`bch`] — BCH(31,21,2) syndrome correction + even parity (the per-codeword
//!   integrity layer). Spec-anchored: generator polynomial and idle/sync
//!   constants cited to ITU-R M.584-2.
//! - [`frame`] — batch/codeword framing: address codewords (capcode =
//!   `(addr18 << 3) | frame_position`, 2 function bits), message codewords (20
//!   payload bits → numeric 4-bit-per-char, or alphanumeric 7-bit-per-char,
//!   both sent bit-No.1-first per ITU-R M.584-2 §2.1/§2.2, with full Table 3
//!   numeric special characters and alpha continuation across codewords), idle
//!   handling. Spec-anchored.
//! - [`demod`] — 2-FSK NRZ frequency-discriminator demod (clipped, matched
//!   filter, clock steered on the filtered signal) + soft bit values.
//! - [`modulate`] — waveform synthesis used ONLY by the synthetic
//!   modulate→AWGN→demod BER test.
//!
//! [`PocsagChannelDecoder`] is the channelized IQ entry point (mirrors the
//! NAVTEX template): it owns an [`xng_dsp::Ddc`] that mixes a wideband capture
//! by `freq_offset_hz` and decimates to [`CHANNEL_RATE`], runs the FSK demod at
//! a configured baud, hunts the preamble + sync codeword, then BCH-corrects and
//! decodes each batch into [`PocsagFrame`]s. [`to_message`] normalizes those
//! into the [`xng_types`] bus form. The baud may be fixed (512/1200/2400) or
//! all three at once ([`PocsagChannelDecoder::new_auto`]), which is what the
//! runtime uses.
//!
//! VERIFICATION: the DECODE/framing core (BCH, codeword layout, text tables) is
//! validated against hand-constructed, spec-cited codewords — NOT against the
//! modulator. The DEMOD front end is checked on the multimon-ng test
//! recordings (512/1200/2400 bit/s; bench gate `pocsag_offair`, notes in
//! docs/notes/POCSAG.md) and by synthetic modulate→complex-AWGN→demod runs.

pub mod bch;
pub mod demod;
pub mod frame;
pub mod modulate;

use chrono::Utc;
use frame::Codeword;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Internal demod sample rate, 38.4 kS/s. A common integer multiple of all
/// three POCSAG bauds — 38400 = 75·512 = 32·1200 = 16·2400 — so every baud has
/// a whole number of samples per bit, and it comfortably carries the ±4.5 kHz
/// FSK deviation (Nyquist 19.2 kHz).
pub const CHANNEL_RATE: f64 = 38_400.0;

/// One-sided DDC passband: passes both ±4.5 kHz FSK tones plus realistic
/// carrier tuning offset, while staying well inside the channel rate.
pub const CHANNEL_PASSBAND_HZ: f64 = 7_500.0;

/// Maximum bit errors tolerated when matching the 32-bit frame-sync codeword.
const SYNC_MAX_ERR: u32 = 2;

/// One fully decoded POCSAG message extracted from a batch.
#[derive(Debug, Clone, PartialEq)]
pub struct PocsagFrame {
    /// Pager capcode (full 21-bit address: `(addr18 << 3) | frame_position`).
    pub capcode: u32,
    /// 2-bit function code from the address codeword.
    pub function: u8,
    /// Baud the batch was decoded at.
    pub baud: u32,
    /// Message class: `"numeric"`, `"alpha"`, or `"tone"` (no message body).
    pub kind: PocsagKind,
    /// Decoded message text (empty for a tone-only page).
    pub text: String,
    /// Number of BCH-corrected bit errors across the codewords of this message.
    pub fec_corrected: u32,
    /// Message codewords BCH could not correct (kept as received; the text
    /// may hold wrong characters there).
    pub damaged: u32,
    /// The raw 32-bit codewords (address + message) this frame decoded from,
    /// big-endian bytes, for re-decoding / provenance.
    pub raw: Vec<u8>,
}

/// POCSAG message class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PocsagKind {
    /// Numeric paging (4-bit BCD-style digits).
    Numeric,
    /// Alphanumeric paging (7-bit ASCII).
    Alpha,
    /// Tone-only page (address codeword with no following message codewords).
    Tone,
}

impl PocsagKind {
    /// The bus `kind` string emitted in [`MessageBody::Pocsag`].
    pub fn as_str(self) -> &'static str {
        match self {
            PocsagKind::Numeric => "numeric",
            PocsagKind::Alpha => "alpha",
            PocsagKind::Tone => "tone",
        }
    }
}

/// Decode every batch in a recovered bit history (any polarity) in one go.
///
/// Runs the same streaming batch reader the channel decoder uses: hunt the
/// frame-sync codeword, check that the batch behind it is real, then read
/// batch after batch while the sync keeps coming, carrying messages across
/// batch boundaries.
pub fn decode_bits(bits: &[u8], baud: u32) -> Vec<PocsagFrame> {
    let mut r = BatchReader::new(baud);
    let mut out = r.push(bits);
    out.extend(r.flush());
    out
}

/// Fewest codewords (of 16) that must be BCH-valid with at most one corrected
/// bit before a newly found sync is believed. A random 32-bit word is that
/// close to a codeword about 1.6% of the time, so a chance sync match in noise
/// (or on a wrong-baud lane) practically never passes, while a real batch
/// passes even with a few damaged codewords.
const BATCH_MIN_GOOD: usize = 6;

/// Least reliable bits of a codeword the soft repair may flip.
const CHASE_BITS: usize = 6;

/// Streaming POCSAG batch reader over a demodulated bit stream at one baud.
///
/// States: hunting for the sync codeword (either polarity), or locked with a
/// polarity and the bit position of the next codeword. A batch is read only
/// once all 16 of its codewords have arrived, so messages are reported once,
/// whole. After each batch the next sync is expected right behind it; when it
/// is missing the reader goes back to hunting. The message being built stays
/// open across batches and closes on an idle codeword, the next address, loss
/// of sync or [`flush`](Self::flush).
pub struct BatchReader {
    baud: u32,
    bits: Vec<u8>,
    /// Soft value per bit (same index as `bits`); empty when the caller only
    /// has hard bits.
    soft: Vec<f32>,
    /// Next bit index to examine.
    pos: usize,
    /// Locked polarity; `None` while hunting.
    locked: Option<bool>,
    cur: Option<MsgBuilder>,
    batches: u64,
    /// A batch was just read: its successor's sync word comes next.
    expect_sync: bool,
}

impl BatchReader {
    /// Reader for a lane demodulated at `baud`.
    pub fn new(baud: u32) -> Self {
        Self {
            baud,
            bits: Vec::new(),
            soft: Vec::new(),
            pos: 0,
            locked: None,
            cur: None,
            batches: 0,
            expect_sync: false,
        }
    }

    /// Batches decoded so far.
    pub fn batches(&self) -> u64 {
        self.batches
    }

    /// Append demodulated bits; returns the messages completed by them.
    pub fn push(&mut self, new_bits: &[u8]) -> Vec<PocsagFrame> {
        self.push_soft(new_bits, &[])
    }

    /// Append demodulated bits with their soft values (sign = decision,
    /// magnitude = confidence; pass `&[]` for hard bits only). Soft values let
    /// a codeword with more errors than BCH corrects be repaired by also
    /// flipping its least reliable bits.
    pub fn push_soft(&mut self, new_bits: &[u8], soft: &[f32]) -> Vec<PocsagFrame> {
        if soft.len() == new_bits.len() && self.soft.len() == self.bits.len() {
            self.soft.extend_from_slice(soft);
        } else {
            self.soft.clear();
        }
        self.bits.extend_from_slice(new_bits);
        let mut out = Vec::new();
        let batch_bits = frame::CODEWORDS_PER_BATCH * 32;
        loop {
            match self.locked {
                None => {
                    // Hunt: need a sync word and its whole batch behind it.
                    if self.pos + 32 + batch_bits > self.bits.len() {
                        break;
                    }
                    let end = self.bits.len() - 32 - batch_bits;
                    let mut found = None;
                    for off in self.pos..=end {
                        let w = demod::word_at(&self.bits, off).unwrap();
                        let inv = if (w ^ bch::SYNC_CODEWORD).count_ones() <= SYNC_MAX_ERR {
                            false
                        } else if (!w ^ bch::SYNC_CODEWORD).count_ones() <= SYNC_MAX_ERR {
                            true
                        } else {
                            continue;
                        };
                        if self.batch_looks_real(off + 32, inv) {
                            found = Some((off, inv));
                            break;
                        }
                    }
                    match found {
                        Some((off, inv)) => {
                            self.locked = Some(inv);
                            self.pos = off + 32;
                        }
                        None => {
                            self.pos = end + 1;
                            break;
                        }
                    }
                }
                Some(inv) if self.expect_sync => {
                    // The next batch's sync should follow at once.
                    if self.pos + 32 > self.bits.len() {
                        break;
                    }
                    self.expect_sync = false;
                    self.check_next_sync(inv, &mut out);
                }
                Some(inv) => {
                    if self.pos + batch_bits > self.bits.len() {
                        break;
                    }
                    self.read_batch(self.pos, inv, &mut out);
                    self.batches += 1;
                    self.pos += batch_bits;
                    self.expect_sync = true;
                }
            }
        }
        // Keep the bit history short: everything before `pos` is consumed.
        let keep_from = self.pos.saturating_sub(64);
        if keep_from > 8192 {
            self.bits.drain(..keep_from);
            if !self.soft.is_empty() {
                self.soft.drain(..keep_from);
            }
            self.pos -= keep_from;
        }
        out
    }

    /// End of input: read the codewords of a batch cut short by the end of
    /// the recording, then close any message still open.
    pub fn flush(&mut self) -> Vec<PocsagFrame> {
        let mut out = Vec::new();
        if let (Some(inv), false) = (self.locked, self.expect_sync) {
            let whole =
                (self.bits.len().saturating_sub(self.pos) / 32).min(frame::CODEWORDS_PER_BATCH);
            if whole > 0 {
                self.read_codewords(self.pos, whole, inv, &mut out);
                self.pos += whole * 32;
            }
        }
        out.extend(self.cur.take().map(|b| b.finish()));
        out
    }

    fn check_next_sync(&mut self, inv: bool, out: &mut Vec<PocsagFrame>) {
        let mut w = demod::word_at(&self.bits, self.pos).unwrap();
        if inv {
            w = !w;
        }
        if (w ^ bch::SYNC_CODEWORD).count_ones() <= SYNC_MAX_ERR {
            self.pos += 32;
        } else {
            // Transmission over (or sync lost): close the message and hunt.
            if let Some(b) = self.cur.take() {
                out.push(b.finish());
            }
            self.locked = None;
        }
    }

    fn batch_looks_real(&self, start: usize, inv: bool) -> bool {
        let good = (0..frame::CODEWORDS_PER_BATCH)
            .filter(|i| {
                let mut w = demod::word_at(&self.bits, start + i * 32).unwrap();
                if inv {
                    w = !w;
                }
                matches!(bch::correct(w), Some((_, e)) if e <= 1)
            })
            .count();
        good >= BATCH_MIN_GOOD
    }

    /// Soft repair of a codeword BCH alone could not correct: flip one or two
    /// of its [`CHASE_BITS`] least reliable bits, then let BCH correct at most
    /// one more. Three errors at most in all, so a codeword is only accepted
    /// when the bits it changes were the doubtful ones.
    fn chase(&self, at: usize, w: u32) -> Option<(u32, u32)> {
        if self.soft.len() != self.bits.len() || at + 32 > self.soft.len() {
            return None;
        }
        let mut order: Vec<usize> = (0..32).collect();
        order.sort_by(|&a, &b| self.soft[at + a].abs().total_cmp(&self.soft[at + b].abs()));
        let weak: Vec<u32> = order[..CHASE_BITS]
            .iter()
            .map(|&i| 1u32 << (31 - i))
            .collect();
        let mut best: Option<(u32, u32)> = None;
        for i in 0..CHASE_BITS {
            for j in i..CHASE_BITS {
                let flip = if i == j { weak[i] } else { weak[i] | weak[j] };
                let n = flip.count_ones();
                if let Some((cw, e)) = bch::correct(w ^ flip) {
                    if e <= 1 && best.is_none_or(|(_, b)| n + e < b) {
                        best = Some((cw, n + e));
                    }
                }
            }
        }
        best
    }

    fn read_batch(&mut self, start: usize, inv: bool, out: &mut Vec<PocsagFrame>) {
        self.read_codewords(start, frame::CODEWORDS_PER_BATCH, inv, out);
    }

    fn read_codewords(
        &mut self,
        start: usize,
        count: usize,
        inv: bool,
        out: &mut Vec<PocsagFrame>,
    ) {
        for idx in 0..count {
            let mut w = demod::word_at(&self.bits, start + idx * 32).unwrap();
            if inv {
                w = !w;
            }
            let frame_position = (idx / 2) as u8;
            let Some((cw, corrected)) = bch::correct(w).or_else(|| self.chase(start + idx * 32, w))
            else {
                // Uncorrectable. Inside a message, keep its 20 payload bits as
                // received (best effort, so the text keeps its length and the
                // rest of the message stays aligned) and mark the message.
                if let Some(b) = self.cur.as_mut() {
                    if w >> 31 == 1 {
                        b.push_damaged((w >> 11) & 0xF_FFFF);
                    } else {
                        // A damaged codeword that looks like an address: the
                        // message most likely ended; close it.
                        out.push(self.cur.take().unwrap().finish());
                    }
                }
                continue;
            };
            match frame::classify(cw, frame_position) {
                Codeword::Address { capcode, function } => {
                    if let Some(b) = self.cur.take() {
                        out.push(b.finish());
                    }
                    self.cur = Some(MsgBuilder::new(capcode, function, self.baud, corrected));
                }
                Codeword::Message { payload20 } => {
                    if let Some(b) = self.cur.as_mut() {
                        b.push_payload(payload20, corrected);
                    }
                    // Message codewords with no address are orphans: dropped.
                }
                Codeword::Idle => {
                    if let Some(b) = self.cur.take() {
                        out.push(b.finish());
                    }
                }
            }
        }
    }
}

/// Accumulates one message: address fields + concatenated message payloads.
struct MsgBuilder {
    capcode: u32,
    function: u8,
    baud: u32,
    payloads: Vec<u32>,
    fec_corrected: u32,
    damaged: u32,
    raw_words: Vec<u32>,
}

impl MsgBuilder {
    fn new(capcode: u32, function: u8, baud: u32, addr_corrected: u32) -> Self {
        let addr_word = bch::encode((((capcode >> 3) << 2) | function as u32) & 0x1F_FFFF);
        Self {
            capcode,
            function,
            baud,
            payloads: Vec::new(),
            fec_corrected: addr_corrected,
            damaged: 0,
            raw_words: vec![addr_word],
        }
    }

    fn push_payload(&mut self, payload20: u32, corrected: u32) {
        // Reconstruct the canonical message codeword for raw output.
        let data21 = (1 << 20) | payload20; // flag=1
        self.raw_words.push(bch::encode(data21));
        self.payloads.push(payload20);
        self.fec_corrected += corrected;
    }

    fn push_damaged(&mut self, payload20: u32) {
        self.raw_words.push((1 << 31) | (payload20 << 11));
        self.payloads.push(payload20);
        self.damaged += 1;
    }

    fn finish(self) -> PocsagFrame {
        let raw = self
            .raw_words
            .iter()
            .flat_map(|w| w.to_be_bytes())
            .collect();
        if self.payloads.is_empty() {
            return PocsagFrame {
                capcode: self.capcode,
                function: self.function,
                baud: self.baud,
                kind: PocsagKind::Tone,
                text: String::new(),
                fec_corrected: self.fec_corrected,
                damaged: self.damaged,
                raw,
            };
        }
        let bits = frame::message_bits(&self.payloads);
        let (kind, text) = frame::choose_text(&bits, self.function);
        PocsagFrame {
            capcode: self.capcode,
            function: self.function,
            baud: self.baud,
            kind,
            text,
            fec_corrected: self.fec_corrected,
            damaged: self.damaged,
            raw,
        }
    }
}

/// One demod lane: an FSK demod at one baud and its batch reader.
struct BaudLane {
    baud: u32,
    demod: demod::FskDemod,
    reader: BatchReader,
    bits: Vec<u8>,
}

impl BaudLane {
    fn new(baud: u32) -> Self {
        Self {
            baud,
            demod: demod::FskDemod::new(baud as f64),
            reader: BatchReader::new(baud),
            bits: Vec::new(),
        }
    }

    fn feed(&mut self, channel: &[Complex<f32>]) -> Vec<PocsagFrame> {
        self.bits.clear();
        self.demod.process(channel, &mut self.bits);
        let soft = self.demod.take_soft();
        self.reader.push_soft(&self.bits, &soft)
    }
}

/// Decodes one POCSAG channel out of a wideband capture.
///
/// Mirrors the NAVTEX [`xng_mode_navtex::NavtexChannelDecoder`] contract: owns
/// an internal [`Ddc`] that mixes by `freq_offset_hz` and decimates the capture
/// to [`CHANNEL_RATE`], runs the FSK demod and emits [`PocsagFrame`]s as
/// messages complete.
///
/// - **Fixed baud** ([`PocsagChannelDecoder::new`] with `baud` in
///   {512, 1200, 2400}): one demod at that rate.
/// - **Auto baud** ([`PocsagChannelDecoder::new_auto`], or `new(.., 0)`): all
///   three rates are demodulated all the time off the same channel IQ (the
///   shared [`CHANNEL_RATE`] is a whole number of samples per bit for each).
///   Many paging networks send 512 and 1200 (or 1200 and 2400) bit/s
///   transmissions on one frequency, so no rate is ever locked out; a lane only
///   reports after it finds a sync codeword followed by a believable batch.
pub struct PocsagChannelDecoder {
    ddc: Option<Ddc>,
    lanes: Vec<BaudLane>,
    channel_buf: Vec<Complex<f32>>,
    /// Lane index that most recently decoded a batch.
    last: Option<usize>,
}

impl PocsagChannelDecoder {
    /// `input_rate` is any capture rate ≥ [`CHANNEL_RATE`] (a non-integer
    /// multiple is resampled by the DDC). `freq_offset_hz` is the POCSAG
    /// channel center relative to the capture center. `baud` must be one of
    /// 512 / 1200 / 2400 — **or `0` to select auto-detect** (equivalent to
    /// [`new_auto`](Self::new_auto)).
    pub fn new(input_rate: f64, freq_offset_hz: f64, baud: u32) -> Result<Self, String> {
        if baud == 0 {
            return Self::new_auto(input_rate, freq_offset_hz);
        }
        if !demod::BAUDS.contains(&(baud as f64)) {
            return Err(format!(
                "unsupported POCSAG baud {baud}; use 512/1200/2400 or 0 for auto"
            ));
        }
        Ok(Self {
            ddc: Self::make_ddc(input_rate, freq_offset_hz)?,
            lanes: vec![BaudLane::new(baud)],
            channel_buf: Vec::new(),
            last: None,
        })
    }

    /// Decode every POCSAG rate (512 / 1200 / 2400) at once. Use this when the
    /// rate of the channel is unknown or mixed.
    pub fn new_auto(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        Ok(Self {
            ddc: Self::make_ddc(input_rate, freq_offset_hz)?,
            lanes: demod::BAUDS
                .iter()
                .map(|&b| BaudLane::new(b as u32))
                .collect(),
            channel_buf: Vec::new(),
            last: None,
        })
    }

    fn make_ddc(input_rate: f64, freq_offset_hz: f64) -> Result<Option<Ddc>, String> {
        if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            Ok(None)
        } else {
            Ok(Some(Ddc::new(
                input_rate,
                CHANNEL_RATE,
                freq_offset_hz,
                CHANNEL_PASSBAND_HZ,
            )?))
        }
    }

    /// The baud in use: the fixed rate, or in auto mode the rate that most
    /// recently decoded a batch (`None` until one has).
    pub fn baud(&self) -> Option<u32> {
        if self.lanes.len() == 1 {
            return Some(self.lanes[0].baud);
        }
        self.last.map(|i| self.lanes[i].baud)
    }

    /// Feed capture IQ; returns newly completed POCSAG messages.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<PocsagFrame> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        let mut out = Vec::new();
        for (i, lane) in self.lanes.iter_mut().enumerate() {
            let before = lane.reader.batches();
            out.extend(lane.feed(channel));
            if lane.reader.batches() > before {
                self.last = Some(i);
            }
        }
        out
    }

    /// Close messages still open at the end of a recording.
    pub fn flush(&mut self) -> Vec<PocsagFrame> {
        self.lanes
            .iter_mut()
            .flat_map(|l| l.reader.flush())
            .collect()
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        let i = self.last.unwrap_or(0);
        self.lanes[i].demod.level_dbfs()
    }
}

/// Convert a decoded POCSAG frame into the normalized bus message.
///
/// `kind` is the message class (`numeric` / `alpha` / `tone`); `details` is a
/// JSON object with `capcode`, `function`, `baud`, and `text`. `decode.crc_ok`
/// is true when every codeword passed BCH+parity (possibly after correction)
/// and false when some message codeword could not be corrected (`damaged`);
/// `fec_corrected` carries the total bits flipped by BCH.
pub fn to_message(
    f: &PocsagFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    let details = serde_json::json!({
        "capcode": f.capcode,
        "function": f.function,
        "baud": f.baud,
        "text": f.text,
        "damaged": f.damaged,
    });
    Message {
        mode: Mode::Pocsag,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: f.damaged == 0,
            fec_corrected: Some(f.fec_corrected),
            errors: None,
        },
        body: MessageBody::Pocsag {
            kind: f.kind.as_str().to_string(),
            details,
        },
        raw: Some(f.raw.clone()),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_rate_is_integer_bit_multiple_for_all_bauds() {
        for &baud in &demod::BAUDS {
            let spb = CHANNEL_RATE / baud;
            assert_eq!(
                spb.fract(),
                0.0,
                "{baud} Bd → {spb} samples/bit not integer"
            );
        }
        // Output rate must carry the two-sided passband (Nyquist).
        assert!(CHANNEL_RATE >= 2.0 * CHANNEL_PASSBAND_HZ);
    }

    /// End-to-end DECODE test against a SPEC-CONSTRUCTED batch (no modulator):
    /// hand-build an address codeword + alphanumeric message codewords with
    /// correct BCH/parity per ITU-R M.584-2, run the bit-level decoder, and
    /// assert capcode/function/text. This is spec ground truth, not a modulator
    /// round-trip.
    #[test]
    fn decode_bits_recovers_spec_alpha_message() {
        let capcode = 1_234_568u32; // low 3 bits select frame position 0
        let function = 3u8; // alphanumeric
        let frame_position = (capcode & 0x7) as u8;
        assert_eq!(
            frame_position, 0,
            "test fixture: capcode must land in frame 0"
        );
        let addr_data = ((capcode >> 3) << 2) | function as u32;
        let addr_cw = bch::encode(addr_data);

        // Encode "HI" as 7-bit LSB-first into 20-bit message payloads.
        let mut msg_bits = Vec::new();
        for &ch in b"HI" {
            for i in 0..7 {
                msg_bits.push((ch >> i) & 1);
            }
        }
        // Pad to a multiple of 20 with 0 (NUL padding, trimmed on decode).
        while msg_bits.len() % 20 != 0 {
            msg_bits.push(0);
        }
        let mut msg_cws = Vec::new();
        for chunk in msg_bits.chunks(20) {
            let mut payload = 0u32;
            for &b in chunk {
                payload = (payload << 1) | b as u32; // MSB-first
            }
            msg_cws.push(bch::encode((1 << 20) | payload));
        }

        // Lay out the batch: address in frame 0 / codeword 0, message after.
        let mut codewords = vec![addr_cw];
        codewords.extend(&msg_cws);
        while codewords.len() < frame::CODEWORDS_PER_BATCH {
            codewords.push(bch::IDLE_CODEWORD);
        }

        // Build the on-air bit stream (preamble + sync + codewords) WITHOUT a
        // modulator — just the bits.
        let bits = modulate::frame_bits(64, &codewords);
        let frames = decode_bits(&bits, 1200);
        assert_eq!(frames.len(), 1, "expected exactly one message");
        let f = &frames[0];
        assert_eq!(f.capcode, capcode);
        assert_eq!(f.function, function);
        assert_eq!(f.kind, PocsagKind::Alpha);
        assert_eq!(f.text, "HI");
    }

    /// Spec-constructed numeric page: digits "0123456789".
    ///
    /// Ground truth is ITU-R M.584-2 Annex 1 §2.1 + Table 3: each 4-bit numeric
    /// value is transmitted **bit No.1 (LSB) first**, and §2.1 pads the unused
    /// tail of the last codeword with the Space character (value 12 = `0b1100`).
    #[test]
    fn decode_bits_recovers_spec_numeric_message() {
        let capcode = 8u32; // addr18=1, frame position 0
        let function = 0u8; // numeric
        let frame_position = (capcode & 0x7) as u8;
        assert_eq!(frame_position, 0);
        let addr_cw = bch::encode((((capcode >> 3) << 2) | function as u32) & 0x1F_FFFF);

        // Numeric: 4 bits per digit, transmitted LSB-first (spec §2.1). For the
        // digits 0-9 the character value V equals the digit.
        let digits = "0123456789";
        let mut nbits = Vec::new();
        for d in digits.bytes() {
            let val = d - b'0';
            for i in 0..4 {
                nbits.push((val >> i) & 1); // bit No.(i+1) first → LSB first
            }
        }
        // §2.1: "Any unwanted part of the last codeword of the message is filled
        // with space characters." Space = value 12 (0b1100), emitted LSB-first.
        while nbits.len() % 20 != 0 {
            for i in 0..4 {
                nbits.push((12u8 >> i) & 1);
            }
        }
        let mut msg_cws = Vec::new();
        for chunk in nbits.chunks(20) {
            let mut payload = 0u32;
            for &b in chunk {
                payload = (payload << 1) | b as u32;
            }
            msg_cws.push(bch::encode((1 << 20) | payload));
        }
        let mut codewords = vec![addr_cw];
        codewords.extend(&msg_cws);
        while codewords.len() < frame::CODEWORDS_PER_BATCH {
            codewords.push(bch::IDLE_CODEWORD);
        }
        let bits = modulate::frame_bits(72, &codewords);
        let frames = decode_bits(&bits, 512);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert_eq!(f.capcode, capcode);
        assert_eq!(f.kind, PocsagKind::Numeric);
        // Leading digits must be exactly the page; trailing spaces are padding.
        assert!(f.text.starts_with("0123456789"), "got {:?}", f.text);
    }

    /// Tone-only page: an address codeword with no message codewords.
    #[test]
    fn decode_bits_recovers_tone_page() {
        let capcode = 42u32;
        let function = 1u8;
        let addr_cw = bch::encode((((capcode >> 3) << 2) | function as u32) & 0x1F_FFFF);
        // Per ITU-R M.584-2 §2.2 the address codeword MUST be transmitted in
        // the frame whose number equals the capcode's low 3 bits (here 42 & 7 =
        // 2 → frame 2 → codeword index 4). Earlier slots are idle.
        let frame_position = (capcode & 0x7) as usize;
        let addr_index = frame_position * 2; // 2 codewords per frame, addr in first
        let mut codewords = vec![bch::IDLE_CODEWORD; addr_index];
        codewords.push(addr_cw);
        while codewords.len() < frame::CODEWORDS_PER_BATCH {
            codewords.push(bch::IDLE_CODEWORD);
        }
        let bits = modulate::frame_bits(64, &codewords);
        let frames = decode_bits(&bits, 2400);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].kind, PocsagKind::Tone);
        assert_eq!(frames[0].capcode, capcode);
        assert!(frames[0].text.is_empty());
    }

    #[test]
    fn to_message_emits_pocsag_body() {
        let f = PocsagFrame {
            capcode: 100,
            function: 3,
            baud: 1200,
            kind: PocsagKind::Alpha,
            text: "TEST".into(),
            fec_corrected: 1,
            damaged: 0,
            raw: vec![0xDE, 0xAD],
        };
        let source = Provenance {
            station: xng_types::StationIdentity::new("XX-TEST-POCSAG"),
            app: xng_types::AppInfo::xng(),
            sdr: None,
            channel: None,
        };
        let msg = to_message(&f, 152_000_000, -30.0, source);
        assert_eq!(msg.mode, Mode::Pocsag);
        match &msg.body {
            MessageBody::Pocsag { kind, details } => {
                assert_eq!(kind, "alpha");
                assert_eq!(details["capcode"], 100);
                assert_eq!(details["function"], 3);
                assert_eq!(details["baud"], 1200);
                assert_eq!(details["text"], "TEST");
            }
            other => panic!("expected Pocsag body, got {other:?}"),
        }
        assert!(msg.decode.crc_ok);
        assert_eq!(msg.decode.fec_corrected, Some(1));
    }

    /// SYNTHETIC DEMOD VALIDATION (reported as synthetic): modulate a real
    /// batch to 2-FSK IQ, add complex AWGN at a controlled SNR, demod, and
    /// require the spec message to be recovered intact. Measures frame
    /// recovery + (implicitly) low BER through the full IQ→bits→BCH→text chain.
    #[test]
    fn demod_ber_synth_iq() {
        let baud = 1200u32;
        let capcode = 1_234_568u32;
        let function = 3u8;
        let addr_cw = bch::encode((((capcode >> 3) << 2) | function as u32) & 0x1F_FFFF);
        // "PAGE" alphanumeric.
        let mut msg_bits = Vec::new();
        for &ch in b"PAGE" {
            for i in 0..7 {
                msg_bits.push((ch >> i) & 1);
            }
        }
        while msg_bits.len() % 20 != 0 {
            msg_bits.push(0);
        }
        let mut msg_cws = Vec::new();
        for chunk in msg_bits.chunks(20) {
            let mut payload = 0u32;
            for &b in chunk {
                payload = (payload << 1) | b as u32;
            }
            msg_cws.push(bch::encode((1 << 20) | payload));
        }
        let mut codewords = vec![addr_cw];
        codewords.extend(&msg_cws);
        while codewords.len() < frame::CODEWORDS_PER_BATCH {
            codewords.push(bch::IDLE_CODEWORD);
        }
        // Full preamble (>=576 bits) so the demod's DC/timing loops settle.
        let bits = modulate::frame_bits(600, &codewords);
        let iq = modulate::modulate_iq(&bits, CHANNEL_RATE, baud as f64, 800.0, 1.0);

        // Add AWGN at a moderate SNR; BCH(31,21,2) + per-codeword correction
        // should still recover the spec message. (Synthetic; no real RF.)
        let snr_db = 14.0;
        let noisy = modulate::add_awgn(&iq, snr_db, 0xC0FFEE);

        let mut dec = PocsagChannelDecoder::new(CHANNEL_RATE, 800.0, baud).unwrap();
        let frames = dec.process(&noisy);
        assert!(
            frames
                .iter()
                .any(|f| f.capcode == capcode && f.kind == PocsagKind::Alpha && f.text == "PAGE"),
            "synthetic AWGN demod @ {snr_db} dB SNR failed to recover the page; got {frames:?}"
        );
    }

    /// SYNTHETIC raw-BER measurement (reported as synthetic) across all three
    /// bauds. Modulate a known pseudo-random NRZ bit pattern, add complex AWGN
    /// at a controlled SNR, demod, align to the sync codeword, and count bit
    /// errors over the data region. Asserts the raw (pre-FEC) BER is low enough
    /// at a moderate SNR that BCH(31,21,2) can clean up the residual — this is
    /// the demod-layer validation, distinct from the spec-anchored framing
    /// tests. No real-RF IQ is available, so this is purely synthetic.
    #[test]
    fn demod_raw_ber_synth_iq_all_bauds() {
        for &baud in &demod::BAUDS {
            let baud_u = baud as u32;
            // A deterministic pseudo-random payload of codewords (valid BCH so
            // the bit pattern is realistic), preceded by the standard preamble.
            let mut codewords = Vec::new();
            let mut lfsr = 0xACE1u32;
            for _ in 0..frame::CODEWORDS_PER_BATCH {
                // 21 data bits from a tiny LFSR.
                let mut data = 0u32;
                for _ in 0..21 {
                    let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                    lfsr = (lfsr >> 1) | (bit << 15);
                    data = (data << 1) | bit;
                }
                codewords.push(bch::encode(data & 0x1F_FFFF));
            }
            let tx_bits = modulate::frame_bits(600, &codewords);
            let iq = modulate::modulate_iq(&tx_bits, CHANNEL_RATE, baud, 600.0, 1.0);
            let snr_db = 12.0;
            let noisy = modulate::add_awgn(&iq, snr_db, 0x1234_5678 ^ baud_u as u64);

            // Demod to bits and align on the sync codeword.
            let mut d = demod::FskDemod::new(baud);
            let mut rx = Vec::new();
            d.process(&noisy, &mut rx);
            let (sync_off, inverted) =
                demod::find_sync(&rx, SYNC_MAX_ERR).expect("sync must lock in BER test");
            let data_start = sync_off + 32;

            // Compare the demodulated codeword bits to the transmitted ones.
            let tx_data = &tx_bits[600 + 32..]; // skip preamble + sync
            let mut errors = 0usize;
            let mut total = 0usize;
            for (k, &t) in tx_data.iter().enumerate() {
                let ri = data_start + k;
                if ri >= rx.len() {
                    break;
                }
                let mut r = rx[ri];
                if inverted {
                    r ^= 1;
                }
                if r != t {
                    errors += 1;
                }
                total += 1;
            }
            let ber = errors as f64 / total.max(1) as f64;
            assert!(total > 400, "{baud_u} Bd: too few bits compared ({total})");
            // At 12 dB SNR the raw BER through this discriminator demod should be
            // small (well under 5%); BCH then corrects the rest. This is a
            // synthetic AWGN figure, not a real-RF claim.
            assert!(
                ber < 0.05,
                "{baud_u} Bd @ {snr_db} dB: raw BER {ber:.4} too high ({errors}/{total})"
            );
        }
    }

    /// Build the codewords of a single-batch alphanumeric page (address in
    /// frame 0 + 7-bit LSB-first message codewords, idle-padded to a full
    /// batch). Shared by the auto-detect tests.
    fn alpha_batch_codewords(capcode: u32, text: &[u8]) -> Vec<u32> {
        let function = 3u8;
        let addr_cw = bch::encode((((capcode >> 3) << 2) | function as u32) & 0x1F_FFFF);
        let mut msg_bits = Vec::new();
        for &ch in text {
            for i in 0..7 {
                msg_bits.push((ch >> i) & 1); // §2.2: bit No.1 (LSB) first
            }
        }
        while msg_bits.len() % 20 != 0 {
            msg_bits.push(0);
        }
        let mut codewords = vec![addr_cw];
        for chunk in msg_bits.chunks(20) {
            let mut payload = 0u32;
            for &b in chunk {
                payload = (payload << 1) | b as u32;
            }
            codewords.push(bch::encode((1 << 20) | payload));
        }
        while codewords.len() < frame::CODEWORDS_PER_BATCH {
            codewords.push(bch::IDLE_CODEWORD);
        }
        codewords
    }

    /// SYNTHETIC AUTO-DETECT VALIDATION (reported as synthetic): for EACH baud
    /// 512/1200/2400, modulate a real batch at that rate, add complex AWGN, and
    /// feed it to a decoder created with `new_auto` (which is NOT told the baud).
    /// The decoder must (a) lock the correct baud purely from the signal and
    /// (b) recover the spec page. This exercises the multi-baud auto path end to
    /// end through modulate→AWGN→demod. No real RF; synthetic.
    #[test]
    fn auto_detect_locks_correct_baud_all_bauds_synth_iq() {
        for &baud in &demod::BAUDS {
            let baud_u = baud as u32;
            let capcode = 1_234_568u32;
            let codewords = alpha_batch_codewords(capcode, b"AUTO");
            // Full preamble so the demod's loops settle before sync.
            let tx_bits = modulate::frame_bits(600, &codewords);
            let iq = modulate::modulate_iq(&tx_bits, CHANNEL_RATE, baud, 800.0, 1.0);
            let noisy = modulate::add_awgn(&iq, 14.0, 0xA17_0DE7 ^ baud_u as u64);

            // No baud given — auto-detect must figure it out from the signal.
            let mut dec = PocsagChannelDecoder::new_auto(CHANNEL_RATE, 800.0).unwrap();
            let frames = dec.process(&noisy);
            assert_eq!(
                dec.baud(),
                Some(baud_u),
                "auto-detect locked the wrong baud for a {baud_u} Bd signal"
            );
            assert!(
                frames.iter().any(|f| f.capcode == capcode
                    && f.kind == PocsagKind::Alpha
                    && f.text == "AUTO"),
                "{baud_u} Bd auto-detect failed to recover the page; got {frames:?}"
            );
            // The recovered frame must report the auto-detected baud.
            assert!(frames.iter().all(|f| f.baud == baud_u));
        }
    }

    /// Auto-detect must NOT false-lock on noise alone (no real POCSAG signal):
    /// `baud()` stays `None` and no frames are emitted. This guards the lock
    /// criterion against chance sync matches on near-random demod output.
    #[test]
    fn auto_detect_does_not_lock_on_pure_noise() {
        // Genuine complex AWGN: add heavy noise to a unit-amplitude carrier so
        // `add_awgn` (which references signal power) produces real noise, then
        // discard the determinism of any tone by using a very low SNR. The
        // result is essentially random IQ — not a POCSAG signal.
        let carrier: Vec<Complex<f32>> = (0..38_400 * 2)
            .map(|n| {
                let p = std::f64::consts::TAU * 1000.0 * n as f64 / CHANNEL_RATE;
                Complex::new(p.cos() as f32, p.sin() as f32)
            })
            .collect();
        let noise = modulate::add_awgn(&carrier, -20.0, 0xDEAD_BEEF); // noise ≫ signal
        let mut dec = PocsagChannelDecoder::new_auto(CHANNEL_RATE, 0.0).unwrap();
        let frames = dec.process(&noise);
        assert_eq!(dec.baud(), None, "auto-detect false-locked on pure noise");
        assert!(
            frames.is_empty(),
            "auto-detect emitted frames from pure noise: {frames:?}"
        );
    }

    /// `new(.., 0)` is the documented alias for `new_auto`: it must route to the
    /// auto path (baud unset until a signal locks it).
    #[test]
    fn new_with_zero_baud_selects_auto() {
        let dec = PocsagChannelDecoder::new(CHANNEL_RATE, 0.0, 0).unwrap();
        assert_eq!(
            dec.baud(),
            None,
            "baud 0 must select auto-detect (no fixed baud)"
        );
        // A fixed-baud decoder reports its baud immediately.
        let fixed = PocsagChannelDecoder::new(CHANNEL_RATE, 0.0, 1200).unwrap();
        assert_eq!(fixed.baud(), Some(1200));
    }
}
