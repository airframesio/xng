//! ARINC 618 frame synchronization, character assembly, and parsing.
//!
//! Block layout (after the SYN SYN SOH sync the deframer hunts for):
//! `Mode(1) Address(7) TechAck(1) Label(2) BlockId(1)` then either
//! `STX Text ETX/ETB` or a bare `ETX` (textless uplink), followed by the
//! 2-byte BCS (no parity) and DEL.
//!
//! Characters are LSB-first with odd parity in bit 8. The BCS is
//! CRC-16/KERMIT over the parity-bearing octets from Mode through ETX/ETB
//! inclusive; appending the two received BCS bytes must leave residue 0.
//!
//! Error correction: a single bit error in a character breaks both that
//! character's odd parity and the CRC, so bad-parity characters localize
//! the search — we try one bit flip per suspect character (8 candidates
//! each, up to 3 suspects) and accept the combination that restores CRC
//! residue 0. If the body is parity-clean but the CRC fails, the error may
//! be in the parity-less BCS bytes themselves; those 16 single-bit flips
//! are tried too.
//!
//! Tone errors: the demod decides a tone per bit and integrates it (1200 Hz =
//! the data bit changes), so one wrong tone decision inverts every data bit
//! after it until the next wrong one. On a weak signal that is the common
//! failure: a stretch of the text comes out inverted (spaces read `_`,
//! `GENERAL` reads `8:1:->3`). An inverted character keeps its odd parity, so
//! the parity search can't see the stretch, only its two ends. When the
//! demod passes its per-bit tone reliability, the corrector also tries
//! undoing one such stretch between two of the least reliable tone decisions
//! and accepts it only when the CRC and every character's parity then check.
//!
//! Since the demod went coherent (2026-12) a wrong decision costs one bit, so
//! these stretches are rare; what is left of them is a half-turn slip of the
//! demod's phase loop, which inverts everything after it, i.e. a stretch that
//! runs to the end of the block. The repair still covers that.

use std::collections::VecDeque;
use crate::fec;
use xng_dsp::checksum::acars_crc;

const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const ETX: u8 = 0x03;
const NAK: u8 = 0x15;
const SYN: u8 = 0x16;
const ETB: u8 = 0x17;
const DEL: u8 = 0x7F;

/// SYN SYN SOH, LSB-first transmit order, oldest bit in bit 0.
const SYNC_PATTERN: u32 = (SOH as u32) << 16 | (SYN as u32) << 8 | SYN as u32;
const SYNC_MASK: u32 = 0xFF_FFFF;
/// Bit errors tolerated in the sync pattern.
const SYNC_MAX_ERRORS: u32 = 1;
/// Header length: mode + address(7) + ack + label(2) + block id.
const HEADER_LEN: usize = 12;
/// Header + STX + max text (220) + suffix, with margin.
const MAX_CHARS: usize = 250;
/// Most bad-parity characters the brute-force parity search will repair.
const MAX_CORRECTABLE: usize = 3;
/// Most bad-parity characters the soft-decision Chase repair will attempt
/// (2 least-reliable bits in `k-1` suspects + O(1) CRC syndrome for the last).
const CHASE_MAX_SUSPECTS: usize = 8;
/// Soft-reliability ceiling for Chase bit flips (clean coherent MSK bits sit
/// around 5.0; genuinely uncertain decisions fall well below this).
const CHASE_MAX_SOFT: f32 = 3.0;
/// Frames that fail CRC with more parity errors than this are discarded as
/// noise (tolerant sync makes false frame starts more common).
const MAX_REPORTED_PARITY_ERRORS: usize = 8;

/// A decoded ACARS frame (single block).
#[derive(Debug, Clone, PartialEq)]
pub struct AcarsFrame {
    pub mode: char,
    /// Aircraft registration, dot-padding stripped; `None` for all-NUL
    /// (squitter/all-call) addresses.
    pub tail: Option<String>,
    /// Technical ack; `None` when NAK (no acknowledgement).
    pub ack: Option<char>,
    /// Two label characters; 0x7F rendered as 'd' by display convention.
    pub label: String,
    /// `None` for NUL block id (uplink).
    pub block_id: Option<char>,
    /// True when the block id is a digit (downlink block identifier).
    pub downlink: bool,
    /// Downlink message sequence number (4 chars), when present.
    pub msg_num: Option<String>,
    /// Downlink flight id (6 chars), when present.
    pub flight: Option<String>,
    pub text: String,
    /// True when the block ended with ETB (more blocks follow).
    pub more_to_come: bool,
    pub crc_ok: bool,
    /// Characters with bad parity after correction (excluding BCS, which
    /// carries none).
    pub parity_errors: u32,
    /// Bits repaired by parity+CRC error correction.
    pub fixed_bits: u32,
    /// Octets from Mode through suffix + BCS (parity bits intact,
    /// post-correction when a repair succeeded).
    pub raw: Vec<u8>,
}

#[derive(Clone, Copy)]
enum State {
    Hunt,
    /// Collecting frame characters; `bcs_remaining` counts the two BCS
    /// bytes once the suffix has been seen.
    Collect { suffix_seen: bool, bcs_remaining: u8 },
}

#[derive(Clone)]
pub struct Deframer {
    shift: u32,
    state: State,
    /// XOR mask resolving the differential-decode polarity ambiguity:
    /// 0 if the sync matched directly, 1 if the inverted stream matched.
    invert: u8,
    cur: u8,
    nbits: u8,
    chars: Vec<u8>,
    /// Indices (into `chars`) of characters that failed odd parity.
    parity_bad: Vec<usize>,
    /// Tone reliability of every bit collected into `chars` (8 per char,
    /// LSB first), from [`Self::push_bit_soft`]; infinite when unknown.
    soft: Vec<f32>,
    /// The block that was being collected when an exact sync arrived inside
    /// it, still running beside the restart (see [`Self::push_bit_soft`]).
    shelved: Option<Box<Deframer>>,
    /// False for a shelved block, which collects as if no sync had appeared.
    restart_on_sync: bool,
    /// Filtered-stream sample position where the current sync matched.
    sync_pos: u64,
    /// Filtered-stream window `(sync_pos, end_pos)` of the most recent failed
    /// or silently dropped block, consumed by [`Self::take_failed_window`].
    failed_window: Option<(u64, u64)>,
    /// Sync position of the block behind the most recently returned frame
    /// (see [`Self::emitted_sync_pos`]).
    emitted_sync: u64,
    /// A CRC-failed block held back at a bad-parity terminator while
    /// collection runs on for the real one, with its `(sync_pos, end_pos)`:
    /// returned (and retried) after all if the block then runs away.
    withheld: Option<(AcarsFrame, (u64, u64))>,
    /// Blocks held back that way and then lost behind a restart, oldest
    /// first, each with its window (see [`Self::take_orphan`]).
    orphans: VecDeque<(AcarsFrame, (u64, u64))>,
    /// Failures a restart replaced while a shelf was open, newer than the
    /// shelved block: released after the shelf's own outcome, or dropped if
    /// the shelf ends valid (they started on syncs inside a real block).
    behind_shelf: Vec<(AcarsFrame, (u64, u64))>,
    /// Collections started so far, so a restart is told from a completion
    /// without relying on positions (public callers pass none).
    starts: u64,
}

impl Deframer {
    pub fn new() -> Self {
        Self {
            shift: 0,
            state: State::Hunt,
            invert: 0,
            cur: 0,
            nbits: 0,
            chars: Vec::with_capacity(MAX_CHARS),
            parity_bad: Vec::new(),
            soft: Vec::new(),
            shelved: None,
            restart_on_sync: true,
            sync_pos: 0,
            failed_window: None,
            emitted_sync: 0,
            withheld: None,
            orphans: VecDeque::new(),
            behind_shelf: Vec::new(),
            starts: 0,
        }
    }

    /// True while a block is part-way through being collected, i.e. sync has
    /// matched but the BCS has not arrived yet.
    ///
    /// The demod's presence gate is held open whenever this is set, so a
    /// signal that fades part-way through a block is still followed to the end
    /// of it instead of being cut off by the squelch closing underneath.
    pub fn is_collecting(&self) -> bool {
        matches!(self.state, State::Collect { .. }) || self.shelved.is_some()
    }

    /// Push one demodulated bit; returns a frame when one completes.
    ///
    /// Without tone reliabilities the tone-stretch repair is skipped; callers
    /// with a demod should use [`Self::push_bit_soft`] (as `ChannelBack` does).
    pub fn push_bit(&mut self, bit: u8) -> Option<AcarsFrame> {
        self.push_bit_soft(bit, f32::INFINITY)
    }

    /// [`Self::push_bit`] with the demod's tone reliability for this bit
    /// (small = the tone decision was close), used to repair inverted
    /// stretches left by a wrong tone decision.
    ///
    /// A block can't hold SYN SYN SOH: its characters are text and a few
    /// other controls. An exact sync while the block being collected already
    /// fails parity usually means that block began on a false sync in noise
    /// and a real one starts here, so collection restarts on it. But one bit
    /// error in a real block can also leave an exact sync at an unaligned
    /// offset, so the old block is shelved, not dropped: it keeps collecting
    /// beside the restart, and whichever ends with a valid CRC first is kept.
    pub fn push_bit_soft(&mut self, bit: u8, soft: f32) -> Option<AcarsFrame> {
        self.push_bit_soft_pos(bit, soft, 0)
    }

    /// Take the filtered-stream `(sync_pos, end_pos)` window of the most recent
    /// CRC-failed, dropped, or runaway block (for burst-buffered timing retry).
    pub(crate) fn take_failed_window(&mut self) -> Option<(u64, u64)> {
        self.failed_window.take()
    }

    /// Filtered-stream sync position of the block behind the frame the last
    /// [`Self::push_bit_soft_pos`] returned, so a caller can tie the frame to
    /// one transmission.
    pub(crate) fn emitted_sync_pos(&self) -> u64 {
        self.emitted_sync
    }

    /// A CRC-failed block the deframer held back at a bad-parity terminator
    /// (to collect on for the real end) and then lost behind a restart: the
    /// shelf holding it ended without a valid CRC, the restart beside it
    /// ended with one, or another restart replaced it. It was a block heard,
    /// and it came before whatever the last push returned.
    ///
    /// A push can return only one frame, so callers of [`Self::push_bit`] and
    /// [`Self::push_bit_soft`] should drain this after every push, oldest
    /// first, and report what it gives ahead of the pushed result.
    pub fn take_orphan(&mut self) -> Option<AcarsFrame> {
        self.orphans.pop_front().map(|(f, _)| f)
    }

    /// End of input: every failure still held back comes out through
    /// [`Self::take_orphan`], oldest first (the shelved block's, those waiting
    /// behind it, then this collector's own), and the deframer goes back to
    /// hunting. A block cut off mid-way without a terminator is not a frame.
    pub fn end_stream(&mut self) {
        if let Some(mut old) = self.shelved.take() {
            if let Some(h) = old.withheld.take() {
                self.orphans.push_back(h);
            }
            self.release_behind_shelf(false);
        }
        if let Some(h) = self.withheld.take() {
            self.orphans.push_back(h);
        }
        self.state = State::Hunt;
    }

    /// The window of the next failure [`Self::take_orphan_window`] would give.
    pub(crate) fn next_orphan_window(&self) -> Option<(u64, u64)> {
        self.orphans.front().map(|(_, w)| *w)
    }

    /// [`Self::take_orphan`] with the block's filtered-stream window, for the
    /// timing retry.
    pub(crate) fn take_orphan_window(&mut self) -> Option<(AcarsFrame, (u64, u64))> {
        self.orphans.pop_front()
    }

    /// [`Self::push_bit_soft`] with the bit's filtered-stream sample position,
    /// recorded in a failed block's window.
    pub(crate) fn push_bit_soft_pos(&mut self, bit: u8, soft: f32, pos: u64) -> Option<AcarsFrame> {
        // With a shelf already occupied, a restart isn't shelved: a failure
        // this collector is holding back would be lost with it.
        let held_unshelved = if self.shelved.is_some() { self.withheld.clone() } else { None };
        if self.shelved.is_none() && self.restart_on_sync && !self.parity_bad.is_empty() {
            if let State::Collect { .. } = self.state {
                let w = ((self.shift >> 1) | ((bit as u32) << 23)) & SYNC_MASK;
                if w == SYNC_PATTERN || w == SYNC_PATTERN ^ SYNC_MASK {
                    let mut old = self.clone();
                    old.restart_on_sync = false;
                    old.orphans.clear();
                    self.shelved = Some(Box::new(old));
                }
            }
        }
        let (shelved_frame, shelved_window, shelved_sync) = match self.shelved.as_mut() {
            Some(old) => {
                let held = old.withheld.clone();
                let f = old.step(bit, soft, pos);
                let mut w = old.failed_window.take();
                let sync = old.sync_pos;
                if !old.is_collecting() {
                    self.shelved = None;
                    let valid = f.as_ref().is_some_and(|f| f.crc_ok);
                    // Ended without a valid CRC past a block it held back:
                    // that block is the failure to report and retry.
                    if let Some(h) = held.filter(|_| !valid) {
                        self.orphans.push_back(h);
                        w = None;
                    }
                    self.release_behind_shelf(valid);
                }
                (f, w, sync)
            }
            None => (None, None, 0),
        };
        let starts = self.starts;
        let frame = self.step(bit, soft, pos);
        if let Some(h) = held_unshelved.filter(|_| self.starts != starts) {
            // Restarted on a new sync: the held block was heard, after the
            // shelved one if that is still open.
            if self.shelved.is_some() {
                self.behind_shelf.push(h);
            } else {
                self.orphans.push_back(h);
            }
        }
        if let Some(f) = shelved_frame.filter(|f| f.crc_ok) {
            // The shelved block was real; the sync inside it was a bit error.
            self.state = State::Hunt;
            self.withheld = None;
            self.emitted_sync = shelved_sync;
            return Some(f);
        }
        if let Some(f) = frame.as_ref().filter(|f| !f.crc_ok && self.shelved.is_some()) {
            // A failure that ends while the shelf is still open is newer than
            // the shelved block: it waits behind it with its window, so
            // failures come out oldest first (and go if the shelf is valid).
            let w = self.failed_window.take().unwrap_or((self.sync_pos, pos));
            self.behind_shelf.push((f.clone(), w));
            if self.failed_window.is_none() {
                self.failed_window = shelved_window;
            }
            return None;
        }
        if frame.is_some() {
            self.emitted_sync = self.sync_pos;
        }
        if frame.as_ref().is_some_and(|f| f.crc_ok) {
            // A failure the shelf was holding back is still a block heard.
            if let Some(mut old) = self.shelved.take() {
                if let Some(h) = old.withheld.take() {
                    self.orphans.push_back(h);
                }
                self.release_behind_shelf(false);
            }
        }
        // A shelved block that failed is retried like any other, unless the
        // restart failed on the same bit.
        if self.failed_window.is_none() {
            self.failed_window = shelved_window;
        }
        frame
    }

    /// The shelf has ended: what waited behind it follows its outcome into
    /// the orphans, unless the shelved block was valid.
    fn release_behind_shelf(&mut self, shelf_valid: bool) {
        if shelf_valid {
            self.behind_shelf.clear();
        } else {
            self.orphans.extend(self.behind_shelf.drain(..));
        }
    }

    fn step(&mut self, bit: u8, soft: f32, pos: u64) -> Option<AcarsFrame> {
        self.shift = (self.shift >> 1) | ((bit as u32) << 23);

        match self.state {
            State::Hunt => {
                let w = self.shift & SYNC_MASK;
                if (w ^ SYNC_PATTERN).count_ones() <= SYNC_MAX_ERRORS {
                    self.start_collect(0, pos);
                } else if (w ^ SYNC_PATTERN ^ SYNC_MASK).count_ones() <= SYNC_MAX_ERRORS {
                    // Differential polarity flipped: decode inverted.
                    self.start_collect(1, pos);
                }
                None
            }
            State::Collect { suffix_seen, bcs_remaining } => {
                // Restart on an exact sync inside a failing block; the old
                // block is shelved by `push_bit_soft`.
                if self.restart_on_sync && !self.parity_bad.is_empty() {
                    let w = self.shift & SYNC_MASK;
                    if w == SYNC_PATTERN {
                        self.start_collect(0, pos);
                        return None;
                    }
                    if w == SYNC_PATTERN ^ SYNC_MASK {
                        self.start_collect(1, pos);
                        return None;
                    }
                }
                self.cur |= (bit ^ self.invert) << self.nbits;
                self.soft.push(soft);
                self.nbits += 1;
                if self.nbits < 8 {
                    return None;
                }
                let octet = self.cur;
                self.cur = 0;
                self.nbits = 0;
                self.chars.push(octet);

                if suffix_seen {
                    // Collecting the 2 BCS bytes (no parity check).
                    if bcs_remaining > 1 {
                        self.state = State::Collect { suffix_seen: true, bcs_remaining: 1 };
                        return None;
                    }
                    let n = self.chars.len();
                    let etx_bad_parity = n >= 3 && self.chars[n - 3].count_ones().is_multiple_of(2);
                    let frame = self.finish();
                    if frame.as_ref().is_some_and(|f| f.crc_ok) {
                        self.state = State::Hunt;
                        self.withheld = None;
                        return frame;
                    }
                    // A corrupted payload character can alias onto ETX/ETB and
                    // end the block early; when that byte itself broke odd
                    // parity and CRC failed, keep collecting for the real end.
                    if etx_bad_parity && n + 3 < MAX_CHARS {
                        // Hold this failure back; it is still the answer if
                        // no later terminator turns up (see the runaway case).
                        if let Some(f) = frame {
                            self.withheld = Some((f, (self.sync_pos, pos)));
                        }
                        for idx in (n - 2)..n {
                            if self.chars[idx].count_ones().is_multiple_of(2) {
                                self.parity_bad.push(idx);
                            }
                        }
                        self.state = State::Collect { suffix_seen: false, bcs_remaining: 0 };
                        return None;
                    }
                    if pos > self.sync_pos {
                        self.failed_window = Some((self.sync_pos, pos));
                    }
                    self.state = State::Hunt;
                    self.withheld = None;
                    return frame;
                }

                if octet.count_ones() % 2 == 0 {
                    self.parity_bad.push(self.chars.len() - 1);
                }

                let value = octet & 0x7F;
                let idx = self.chars.len() - 1;
                // Suffix can appear at HEADER_LEN (textless uplink: bare ETX
                // in place of STX) or anywhere after the STX.
                if (value == ETX || value == ETB) && idx >= HEADER_LEN {
                    self.state = State::Collect { suffix_seen: true, bcs_remaining: 2 };
                } else if self.chars.len() >= MAX_CHARS {
                    // Runaway (false sync or lost suffix): back to hunting.
                    self.state = State::Hunt;
                    // A block held back at a bad-parity terminator ended
                    // there after all: report it, and retry that window.
                    if let Some((f, w)) = self.withheld.take() {
                        self.failed_window = Some(w);
                        return Some(f);
                    }
                    if pos > self.sync_pos {
                        self.failed_window = Some((self.sync_pos, pos));
                    }
                }
                None
            }
        }
    }

    fn start_collect(&mut self, invert: u8, sync_pos: u64) {
        self.state = State::Collect { suffix_seen: false, bcs_remaining: 0 };
        self.invert = invert;
        self.cur = 0;
        self.nbits = 0;
        self.chars.clear();
        self.parity_bad.clear();
        self.soft.clear();
        self.sync_pos = sync_pos;
        self.withheld = None;
        self.starts += 1;
    }

    fn finish(&mut self) -> Option<AcarsFrame> {
        // chars = Mode .. suffix + 2 BCS bytes; CRC residue over all == 0.
        let n = self.chars.len();
        if n < HEADER_LEN + 1 + 2 {
            return None;
        }
        let mut chars = self.chars.clone();
        let mut parity_errors = self.parity_bad.len() as u32;
        let mut fixed_bits = 0u32;
        let mut crc_ok = acars_crc(&chars) == 0;
        if !crc_ok {
            // A repair is kept only if the repaired block is also well formed
            // (see `valid_acars_structure`). A CRC match on a garbled block can
            // be a miscorrection; one that leaves control bytes in the header
            // or text almost always is. A rejected repair falls through to the
            // next method, and if none holds the block is still reported, as
            // a CRC failure.
            let received = chars.clone();
            if let Some(fixed) =
                well_formed(correct_errors(&mut chars, &self.parity_bad), &mut chars, &received)
            {
                fixed_bits = fixed;
                parity_errors = 0;
                crc_ok = true;
            } else if let Some(fixed) = well_formed(
                correct_tone_errors(&mut chars, &self.soft, self.parity_bad.len()),
                &mut chars,
                &received,
            ) {
                fixed_bits = fixed;
                parity_errors = 0;
                crc_ok = true;
            } else if let Some(fixed) = correct_soft_chase(&mut chars, &self.parity_bad, &self.soft) {
                fixed_bits = fixed;
                parity_errors = 0;
                crc_ok = true;
            } else if self.parity_bad.len() > MAX_REPORTED_PARITY_ERRORS {
                // Unrecoverable noise (likely a false sync) — drop silently.
                return None;
            }
        }
        let suffix = chars[n - 3] & 0x7F;
        let body: Vec<u8> = chars[..n - 3].iter().map(|c| c & 0x7F).collect();

        let mode = body[0] as char;
        let addr = &body[1..8];
        let tail = if addr.iter().all(|&c| c == 0) {
            None
        } else {
            Some(addr.iter().map(|&c| c as char).skip_while(|&c| c == '.').collect::<String>())
        };
        let ack = match body[8] {
            NAK => None,
            c => Some(c as char),
        };
        let label: String = body[9..11]
            .iter()
            .map(|&c| if c == DEL { 'd' } else { c as char })
            .collect();
        let block_id = match body[11] {
            0 => None,
            c => Some(c as char),
        };
        let downlink = matches!(body[11], b'0'..=b'9');

        // Text section: STX then payload (downlinks lead with MSN + flight).
        let mut msg_num = None;
        let mut flight = None;
        let mut text = String::new();
        if body.len() > HEADER_LEN && body[HEADER_LEN] == STX {
            let mut payload = &body[HEADER_LEN + 1..];
            if downlink && payload.len() >= 10 {
                msg_num = Some(payload[..4].iter().map(|&c| c as char).collect());
                flight = Some(payload[4..10].iter().map(|&c| c as char).collect());
                payload = &payload[10..];
            }
            text = payload.iter().map(|&c| c as char).collect();
        }

        Some(AcarsFrame {
            mode,
            tail,
            ack,
            label,
            block_id,
            downlink,
            msg_num,
            flight,
            text,
            more_to_come: suffix == ETB,
            crc_ok,
            parity_errors,
            fixed_bits,
            raw: chars,
        })
    }
}

/// Try to repair a frame that failed its CRC.
///
/// Fast path (ACARS-4.2): a single bit error anywhere in the block —
/// including a parity-less BCS byte — is located in O(1) via the syndrome
/// table (`fec::correct_single_bit`), the acarsdec `syndrom.h` approach.
/// This subsumes the old per-character / per-BCS brute-force scan for the
/// common single-error case and works even when the flipped bit landed in a
/// position that *didn't* break odd parity.
///
/// Slow path: when the syndrome is not a single-bit error, fall back to the
/// parity-guided multi-error search. `suspects` are indices of characters
/// with bad parity; each is assumed to hold exactly one flipped bit, searched
/// jointly (8 candidates per suspect) until the CRC residue is 0. Returns the
/// number of repaired bits, with `chars` left corrected.
fn correct_errors(chars: &mut [u8], suspects: &[usize]) -> Option<u32> {
    // O(1) single-bit lookup first: covers a lone error in the body or in a
    // parity-less BCS byte without any search.
    //
    // A lone flipped bit in a body character always breaks that character's
    // odd parity, and one in a BCS byte breaks none. So the lookup is only
    // believed when the parity errors agree with it: none (error in the BCS)
    // or exactly the corrected character. Otherwise the residue is a
    // multi-bit error that happens to share a single-bit syndrome, and
    // flipping that bit would pass noise off as a good frame (about 1 in 32
    // garbled blocks of typical length would match some entry).
    let mut trial = chars.to_vec();
    if let Some(locus) = fec::correct_single_bit(&mut trial) {
        let idx = chars.len() - 1 - locus.dist_from_end;
        let in_bcs = locus.dist_from_end < 2;
        let agrees = if in_bcs { suspects.is_empty() } else { suspects == [idx] };
        if agrees {
            chars.copy_from_slice(&trial);
            return Some(1);
        }
    }
    if suspects.is_empty() {
        // Parity-clean body and not a single-bit error: nothing the
        // parity-guided search can localize. (The single-bit BCS case was
        // already handled by the syndrome lookup above.)
        return None;
    }
    if suspects.len() > MAX_CORRECTABLE {
        return None;
    }
    // One flipped bit per suspect: walk the 8^k combinations.
    let k = suspects.len();
    let mut bits = vec![0u8; k];
    loop {
        for (i, &idx) in suspects.iter().enumerate() {
            chars[idx] ^= 1 << bits[i];
        }
        if acars_crc(chars) == 0 {
            return Some(k as u32);
        }
        for (i, &idx) in suspects.iter().enumerate() {
            chars[idx] ^= 1 << bits[i];
        }
        // Increment the base-8 counter.
        let mut i = 0;
        loop {
            if i == k {
                return None;
            }
            bits[i] += 1;
            if bits[i] < 8 {
                break;
            }
            bits[i] = 0;
            i += 1;
        }
    }
}

/// Least reliable tone decisions tried as the ends of an inverted stretch.
const TONE_CANDIDATES: usize = 16;

/// Undo one inverted stretch left by two wrong tone decisions (see the
/// module docs). `soft` holds each bit's tone reliability. The stretch runs
/// from one of the [`TONE_CANDIDATES`] least reliable bits up to another
/// (also from the first collected bit, when the first wrong tone fell in the
/// sync, or to the end of the block, for one inside the BCS); each is tried and
/// the first that leaves CRC residue 0, odd parity on every character, and
/// the block's STX/ETX/ETB framing where it was, wins. Its two ends break at
/// most two characters' parity, so blocks with more parity errors are not
/// tried. Returns the number of bits inverted.
///
/// At most 153 stretches per failed block, and a stretch only changes the
/// parity of its two end characters, so few survive to the CRC check. In
/// `tone_repair_never_miscorrects_garbled_blocks` (20000 blocks with errors
/// this can't explain) it fixed 98 and got none wrong; the parity-guided
/// search above accepted 94 wrong ones on the same blocks.
fn correct_tone_errors(chars: &mut [u8], soft: &[f32], parity_errors: usize) -> Option<u32> {
    let nbits = chars.len() * 8;
    if parity_errors > 2 || soft.len() != nbits {
        return None;
    }
    let mut order: Vec<usize> = (0..nbits).filter(|&i| soft[i].is_finite()).collect();
    if order.len() < 2 {
        return None;
    }
    let k = TONE_CANDIDATES.min(order.len());
    order.select_nth_unstable_by(k - 1, |&a, &b| soft[a].total_cmp(&soft[b]));
    let mut ends: Vec<usize> = order[..k].to_vec();
    ends.sort_unstable();
    // A stretch may start at the first collected bit (the first wrong tone
    // fell in the sync) or run to the end of the block.
    if ends.first() != Some(&0) {
        ends.insert(0, 0);
    }
    ends.push(nbits);

    let n = chars.len();
    let structure_ok = |c: &[u8]| {
        // Characters before the BCS keep odd parity, and the framing the
        // deframer found still reads the same.
        c[..n - 2].iter().all(|o| o.count_ones() % 2 == 1)
            && matches!(c[n - 3] & 0x7F, ETX | ETB)
            && if n - 3 == HEADER_LEN {
                true // textless: the suffix sits where STX would be
            } else {
                c[HEADER_LEN] & 0x7F == STX
                    && !c[HEADER_LEN + 1..n - 3].iter().any(|o| matches!(o & 0x7F, ETX | ETB))
            }
    };
    let invert = |c: &mut [u8], from: usize, to: usize| {
        for i in from..to {
            c[i / 8] ^= 1 << (i % 8);
        }
    };
    let mut trial = chars.to_vec();
    for (a, &from) in ends.iter().enumerate() {
        for &to in &ends[a + 1..] {
            invert(&mut trial, from, to);
            if acars_crc(&trial) == 0 && structure_ok(&trial) {
                chars.copy_from_slice(&trial);
                return Some((to - from) as u32);
            }
            invert(&mut trial, from, to);
        }
    }
    None
}

/// Keep a repair (`fixed` bits changed in `chars`) only if the repaired block
/// passes [`valid_acars_structure`]; otherwise put `received` back.
fn well_formed(fixed: Option<u32>, chars: &mut [u8], received: &[u8]) -> Option<u32> {
    let fixed = fixed?;
    if valid_acars_structure(chars) {
        Some(fixed)
    } else {
        chars.copy_from_slice(received);
        None
    }
}

/// Structure check for repaired blocks: rejects CRC matches that a
/// miscorrection left malformed. Looser than ARINC 618 where real traffic is:
/// 618 allows no control characters in text, but maintenance downlinks (H1
/// CFB/DFB reports) carry some, and CR, LF and tab are common everywhere. In
/// 3.9 million CRC-clean off-air ACARS blocks, 0.01% fail this check; those
/// are reported as CRC failures only if they also needed repair.
fn valid_acars_structure(c: &[u8]) -> bool {
    let n = c.len();
    if n < HEADER_LEN + 3 {
        return false;
    }
    if !c[..n - 2].iter().all(|o| o.count_ones() % 2 == 1) {
        return false;
    }
    if !matches!(c[n - 3] & 0x7F, ETX | ETB) {
        return false;
    }
    if n - 3 > HEADER_LEN {
        if c[HEADER_LEN] & 0x7F != STX {
            return false;
        }
        if c[HEADER_LEN + 1..n - 3].iter().any(|o| matches!(o & 0x7F, ETX | ETB)) {
            return false;
        }
    }
    // Mode character.
    if !(0x20..=0x7E).contains(&(c[0] & 0x7F)) {
        return false;
    }
    // Aircraft address, NUL-padded. (c[8], the acknowledgement, may be NAK.)
    for &b in &c[1..8] {
        let v = b & 0x7F;
        if v != 0 && !(0x20..=0x7E).contains(&v) {
            return false;
        }
    }
    // Label; its second character may be DEL.
    for &b in &c[9..11] {
        let v = b & 0x7F;
        if v != DEL && !(0x20..=0x7E).contains(&v) {
            return false;
        }
    }
    // Text: printable, plus CR, LF, tab and NUL.
    if n - 3 > HEADER_LEN + 1 {
        for &b in &c[HEADER_LEN + 1..n - 3] {
            let v = b & 0x7F;
            if !((0x20..=0x7E).contains(&v) || matches!(v, 0x0A | 0x0D | 0x09 | 0x00)) {
                return false;
            }
        }
    }
    true
}

/// Soft-decision Chase repair guided by per-bit coherent MSK reliabilities and
/// the O(1) CRC-16 syndrome table.
///
/// Covers three cases beyond [`correct_errors`]:
/// 1. `4..=CHASE_MAX_SUSPECTS` bad-parity characters: tries the 2 least
///    reliable bits (`soft <= CHASE_MAX_SOFT`) in `k - 1` suspects and uses
///    [`fec::locate_single_bit_error`] for the final suspect (≤128 lookups).
/// 2. `0` bad-parity characters with 2 bit flips inside the same body
///    character (odd parity preserved): tries the least reliable body bits and
///    requires the syndrome to land in the exact same byte.
/// 3. `1..=2` bad-parity characters plus 1 bit flip in the parity-less 16-bit
///    BCS: tries the least reliable BCS bits and resolves the remaining body
///    suspect(s) via the syndrome table.
///
/// Every candidate that restores the CRC and passes [`valid_acars_structure`]
/// is weighed by the summed reliability of the bits it flips, and the least
/// costly one is kept: the search order is not a cost order, so the first
/// valid candidate need not be the likeliest.
fn correct_soft_chase(chars: &mut [u8], suspects: &[usize], soft: &[f32]) -> Option<u32> {
    let n = chars.len();
    if n < HEADER_LEN + 3 || soft.len() != n * 8 || !soft.iter().all(|s| s.is_finite()) {
        return None;
    }

    // The least costly valid repair so far: (summed flip reliability, chars).
    let mut best: Option<(f32, Vec<u8>)> = None;
    let mut keep = |cost: f32, trial: &[u8]| {
        if acars_crc(trial) == 0
            && valid_acars_structure(trial)
            && best.as_ref().is_none_or(|(c, _)| cost < *c)
        {
            best = Some((cost, trial.to_vec()));
        }
    };

    let k = suspects.len();
    if (4..=CHASE_MAX_SUSPECTS).contains(&k) {
        let mut sus_bits: Vec<(usize, [u8; 8], f32)> = Vec::with_capacity(k);
        for &idx in suspects {
            let mut order = [0u8, 1, 2, 3, 4, 5, 6, 7];
            order.sort_by(|&a, &b| soft[idx * 8 + a as usize].total_cmp(&soft[idx * 8 + b as usize]));
            let gap = soft[idx * 8 + order[2] as usize] - soft[idx * 8 + order[0] as usize];
            sus_bits.push((idx, order, gap));
        }
        // Leave the most ambiguous suspect for the O(1) syndrome lookup (which
        // checks all 8 of its bits at once).
        sus_bits.sort_by(|a, b| b.2.total_cmp(&a.2));
        let last_idx = sus_bits[k - 1].0;
        let fixed_sus = &sus_bits[..k - 1];

        // Collect 1 or 2 candidate bits (<= CHASE_MAX_SOFT) per fixed suspect.
        let mut cands: Vec<(usize, [u8; 2], usize)> = Vec::with_capacity(k - 1);
        for &(idx, order, _) in fixed_sus {
            if soft[idx * 8 + order[0] as usize] > CHASE_MAX_SOFT {
                return None;
            }
            let len = if soft[idx * 8 + order[1] as usize] <= CHASE_MAX_SOFT { 2 } else { 1 };
            cands.push((idx, [order[0], order[1]], len));
        }

        let mut trial = chars.to_vec();
        let mut combo = [0usize; CHASE_MAX_SUSPECTS];
        'combos: loop {
            let mut cost = 0.0;
            for (i, &(idx, bits, _)) in cands.iter().enumerate() {
                trial[idx] ^= 1 << bits[combo[i]];
                cost += soft[idx * 8 + bits[combo[i]] as usize];
            }
            if let Some(locus) = fec::locate_single_bit_error(acars_crc(&trial)) {
                if locus.dist_from_end < n {
                    let idx = n - 1 - locus.dist_from_end;
                    let s = soft[idx * 8 + locus.bit as usize];
                    if idx == last_idx && s <= CHASE_MAX_SOFT {
                        trial[idx] ^= 1 << locus.bit;
                        keep(cost + s, &trial);
                        trial[idx] ^= 1 << locus.bit;
                    }
                }
            }
            for (i, &(idx, bits, _)) in cands.iter().enumerate() {
                trial[idx] ^= 1 << bits[combo[i]];
            }
            let mut p = 0;
            loop {
                if p == cands.len() {
                    break 'combos;
                }
                combo[p] += 1;
                if combo[p] < cands[p].2 {
                    break;
                }
                combo[p] = 0;
                p += 1;
            }
        }
        return best.map(|(_, t)| {
            chars.copy_from_slice(&t);
            k as u32
        });
    }

    let mut trial = chars.to_vec();
    if suspects.is_empty() {
        // Two bit flips in the same body character preserve odd parity.
        let body_bits = (n - 2) * 8;
        let mut order: Vec<usize> =
            (0..body_bits).filter(|&i| soft[i] <= CHASE_MAX_SOFT).collect();
        if order.len() < 2 {
            return None;
        }
        let top = 24.min(order.len());
        order.select_nth_unstable_by(top - 1, |&a, &b| soft[a].total_cmp(&soft[b]));
        for &pos in &order[..top] {
            let bi = pos / 8;
            let bit = pos % 8;
            trial[bi] ^= 1 << bit;
            if let Some(locus) = fec::locate_single_bit_error(acars_crc(&trial)) {
                if locus.dist_from_end < n {
                    let bi2 = n - 1 - locus.dist_from_end;
                    let s = soft[bi2 * 8 + locus.bit as usize];
                    if bi2 == bi && s <= CHASE_MAX_SOFT {
                        trial[bi2] ^= 1 << locus.bit;
                        keep(soft[pos] + s, &trial);
                        trial[bi2] ^= 1 << locus.bit;
                    }
                }
            }
            trial[bi] ^= 1 << bit;
        }
        return best.map(|(_, t)| {
            chars.copy_from_slice(&t);
            2
        });
    }

    if suspects.len() <= 2 {
        // 1 bit error in the parity-less 16-bit BCS + 1 error per body suspect.
        let bcs_start = (n - 2) * 8;
        let mut bcs_order: Vec<usize> =
            (0..16).filter(|&b| soft[bcs_start + b] <= CHASE_MAX_SOFT).collect();
        bcs_order.sort_by(|&a, &b| soft[bcs_start + a].total_cmp(&soft[bcs_start + b]));
        for &b in bcs_order.iter().take(8) {
            let bi = (n - 2) + (b / 8);
            let bit = b % 8;
            let bcs_cost = soft[bcs_start + b];
            trial[bi] ^= 1 << bit;
            if suspects.len() == 1 {
                let s0 = suspects[0];
                if let Some(locus) = fec::locate_single_bit_error(acars_crc(&trial)) {
                    let s = soft[s0 * 8 + locus.bit as usize];
                    if locus.dist_from_end < n && n - 1 - locus.dist_from_end == s0 && s <= CHASE_MAX_SOFT {
                        trial[s0] ^= 1 << locus.bit;
                        keep(bcs_cost + s, &trial);
                        trial[s0] ^= 1 << locus.bit;
                    }
                }
            } else {
                let (s0, s1) = (suspects[0], suspects[1]);
                let mut o0: Vec<u8> =
                    (0..8u8).filter(|&bit0| soft[s0 * 8 + bit0 as usize] <= CHASE_MAX_SOFT).collect();
                o0.sort_by(|&a, &b| soft[s0 * 8 + a as usize].total_cmp(&soft[s0 * 8 + b as usize]));
                for &b0 in o0.iter().take(4) {
                    trial[s0] ^= 1 << b0;
                    if let Some(locus) = fec::locate_single_bit_error(acars_crc(&trial)) {
                        let s = soft[s1 * 8 + locus.bit as usize];
                        if locus.dist_from_end < n && n - 1 - locus.dist_from_end == s1 && s <= CHASE_MAX_SOFT {
                            trial[s1] ^= 1 << locus.bit;
                            keep(bcs_cost + soft[s0 * 8 + b0 as usize] + s, &trial);
                            trial[s1] ^= 1 << locus.bit;
                        }
                    }
                    trial[s0] ^= 1 << b0;
                }
            }
            trial[bi] ^= 1 << bit;
        }
        let fixed = suspects.len() as u32 + 1;
        return best.map(|(_, t)| {
            chars.copy_from_slice(&t);
            fixed
        });
    }

    None
}

impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modulate::{frame_octets, FrameSpec};

    fn bits_lsb_first(octets: &[u8]) -> Vec<u8> {
        octets.iter().flat_map(|o| (0..8).map(move |i| (o >> i) & 1)).collect()
    }

    fn run(bits: &[u8]) -> Vec<AcarsFrame> {
        let mut d = Deframer::new();
        bits.iter().filter_map(|&b| d.push_bit(b)).collect()
    }

    fn downlink_spec() -> FrameSpec<'static> {
        FrameSpec {
            mode: '2',
            tail: "N471XG",
            ack: None,
            label: "Q0",
            block_id: '5',
            msg_num: Some("M01A"),
            flight: Some("XG0042"),
            text: "TEST MESSAGE",
            etb: false,
        }
    }

    #[test]
    fn decodes_downlink() {
        // ones (idle) + sync + frame
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.crc_ok, "CRC must verify");
        assert_eq!(f.parity_errors, 0);
        assert_eq!(f.mode, '2');
        assert_eq!(f.tail.as_deref(), Some("N471XG"));
        assert_eq!(f.label, "Q0");
        assert_eq!(f.block_id, Some('5'));
        assert!(f.downlink);
        assert_eq!(f.msg_num.as_deref(), Some("M01A"));
        assert_eq!(f.flight.as_deref(), Some("XG0042"));
        assert_eq!(f.text, "TEST MESSAGE");
        assert_eq!(f.ack, None);
        assert!(!f.more_to_come);
    }

    #[test]
    fn real_sync_ends_a_block_begun_on_a_false_one() {
        // Noise that happens to look like SYN SYN SOH starts a block; the
        // garbage after it fails parity, and the real burst (pre-key, sync,
        // frame) arrives before any ETX would end it.
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&[0x41; 20]));
        bits.extend(vec![1u8; 64]);
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].text, "TEST MESSAGE");
    }

    #[test]
    fn single_bit_errors_that_form_a_sync_still_repair() {
        // A one-bit error inside a real block can leave an exact SYN SYN SOH
        // at an unaligned offset (in "AB2 ", flipping bit 4 of the '2' does).
        // The block already fails parity there, so the restart above fires;
        // the block must still reach the repair and decode.
        let mut lost = Vec::new();
        for text in ["AB2 ", "TEST MESSAGE", "POSN 4737.2N 12218.1W,ALT 37000"] {
            let octets = frame_octets(&FrameSpec { text, ..downlink_spec() });
            // Every bit of every character before the STX and in the body.
            // Not the STX, suffix or BCS, and no flip that makes an ETX or ETB:
            // those end the block early or late, which the repair can't fix.
            let stx = HEADER_LEN;
            let suffix = octets.len() - 3;
            for i in (0..suffix).filter(|&i| i != stx) {
                for b in 0..8 {
                    let mut o = octets.clone();
                    o[i] ^= 1 << b;
                    if matches!(o[i] & 0x7F, ETX | ETB) {
                        continue;
                    }
                    let mut bits = vec![1u8; 64];
                    bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
                    bits.extend(bits_lsb_first(&o));
                    bits.extend(vec![1u8; 32]);
                    if !run(&bits).iter().any(|f| f.crc_ok && f.text == text) {
                        lost.push((text, i, b));
                    }
                }
            }
        }
        assert!(lost.is_empty(), "blocks lost to one bit error: {lost:?}");
    }

    #[test]
    fn a_failed_shelved_block_is_handed_to_the_timing_retry() {
        // As above, bit 4 of the '2' in "AB2 " leaves an exact sync inside a
        // real block, so the block is shelved behind a restart. Two flipped
        // bits in one flight character keep its parity and break the CRC, so
        // no repair can save it. Its window must still reach the timing
        // retry, not vanish with the shelf.
        let mut o = frame_octets(&FrameSpec { text: "AB2 ", ..downlink_spec() });
        let at = |o: &[u8], pat: &[u8]| {
            o.windows(pat.len()).position(|w| w.iter().zip(pat).all(|(c, p)| c & 0x7F == *p)).unwrap()
        };
        let two = at(&o, b"AB2 ") + 2;
        o[two] ^= 1 << 4;
        let flight = at(&o, b"XG0042");
        o[flight] ^= 0b11;

        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        let sync = bits.len() as u64 - 1;
        bits.extend(bits_lsb_first(&o));
        bits.extend(vec![1u8; 32]);

        let mut d = Deframer::new();
        let (mut frames, mut windows) = (Vec::new(), Vec::new());
        for (pos, &b) in bits.iter().enumerate() {
            frames.extend(d.push_bit_soft_pos(b, f32::INFINITY, pos as u64));
            windows.extend(d.take_failed_window());
        }
        assert!(!frames.iter().any(|f| f.crc_ok), "the block must fail for this test: {frames:?}");
        assert!(windows.iter().any(|&(s, _)| s == sync), "no window from the real sync at {sync}: {windows:?}");
    }

    #[test]
    fn a_block_held_at_a_bad_parity_terminator_is_reported_if_it_runs_away() {
        // A text character hit into a bad-parity ETX ends the block early,
        // so collection runs on for the real terminator. Here none follows:
        // the block runs away, and the failure held at the ETX must still be
        // reported, with that window for the timing retry.
        let mut o = frame_octets(&FrameSpec { text: "ABCDEFGH", ..downlink_spec() });
        let at = o.iter().position(|c| c & 0x7F == b'D').unwrap();
        o.truncate(at);
        o.push(ETX); // 0x03: even parity, so a bad-parity terminator
        o.extend([0x31, 0x32]); // not its BCS
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        let sync = bits.len() as u64 - 1;
        bits.extend(bits_lsb_first(&o));
        let held_end = bits.len() as u64 - 1;
        // Good-parity text with no terminator, past MAX_CHARS.
        bits.extend(bits_lsb_first(&vec![b'A' | 0x80; MAX_CHARS]));

        let mut d = Deframer::new();
        let (mut frames, mut windows) = (Vec::new(), Vec::new());
        for (pos, &b) in bits.iter().enumerate() {
            frames.extend(d.push_bit_soft_pos(b, f32::INFINITY, pos as u64));
            windows.extend(d.take_failed_window());
        }
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(!frames[0].crc_ok);
        assert_eq!(frames[0].text, "ABC");
        assert_eq!(windows, vec![(sync, held_end)]);
    }

    #[test]
    fn a_held_block_ended_by_a_good_one_is_still_reported() {
        // As above, a block held at a bad-parity terminator, but this time a
        // good block follows before it runs away: the good block ends the
        // shelved collector holding it, and the held failure must come out
        // after all (as an orphan), with its window for the retry.
        let mut o = frame_octets(&FrameSpec { text: "ABCDEFGH", ..downlink_spec() });
        let at = o.iter().position(|c| c & 0x7F == b'D').unwrap();
        o.truncate(at);
        o.push(ETX);
        o.extend([0x31, 0x32]);
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        let sync = bits.len() as u64 - 1;
        bits.extend(bits_lsb_first(&o));
        let held_end = bits.len() as u64 - 1;
        bits.extend(vec![1u8; 64]);
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));

        let mut d = Deframer::new();
        let (mut frames, mut orphans) = (Vec::new(), Vec::new());
        for (pos, &b) in bits.iter().enumerate() {
            frames.extend(d.push_bit_soft_pos(b, f32::INFINITY, pos as u64));
            orphans.extend(d.take_orphan_window());
            assert_eq!(d.take_failed_window(), None, "only the orphan's window is retried");
        }
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(frames[0].crc_ok && frames[0].text == "TEST MESSAGE");
        assert_eq!(orphans.len(), 1, "{orphans:?}");
        let (f, w) = &orphans[0];
        assert!(!f.crc_ok && f.text == "ABC", "{f:?}");
        assert_eq!(*w, (sync, held_end));
    }

    #[test]
    fn a_held_block_replaced_by_a_second_restart_is_still_reported() {
        // Block A fails parity, and an exact sync inside it starts block B
        // (A is shelved). B is held at a bad-parity terminator, and a second
        // exact sync inside B restarts on block C while A's shelf is still
        // occupied, so B can't be shelved. B's held failure must come out.
        let sync = |b: &mut Vec<u8>| b.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut a = frame_octets(&FrameSpec { text: "ABCDEFGHIJKLMNOP", ..downlink_spec() });
        a[3] ^= 0x80; // a tail character with bad parity
        let mut held = frame_octets(&FrameSpec { text: "WXYZ1234", ..downlink_spec() });
        let at = held.iter().position(|c| c & 0x7F == b'Z').unwrap();
        held.truncate(at);
        held.push(ETX);
        held.extend([0x31, 0x32]);

        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A]));
        sync(&mut bits);
        bits.extend(bits_lsb_first(&a[..8]));
        bits.extend([1, 0, 1]); // off A's character boundary
        sync(&mut bits);
        let b_sync = bits.len() as u64 - 1;
        bits.extend(bits_lsb_first(&held));
        let b_end = bits.len() as u64 - 1;
        bits.extend([0, 1]);
        sync(&mut bits);
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        bits.extend(vec![1u8; 16]);

        let mut d = Deframer::new();
        let (mut frames, mut orphans) = (Vec::new(), Vec::new());
        for (pos, &b) in bits.iter().enumerate() {
            frames.extend(d.push_bit_soft_pos(b, f32::INFINITY, pos as u64));
            orphans.extend(d.take_orphan_window());
        }
        assert!(frames.iter().any(|f| f.crc_ok && f.text == "TEST MESSAGE"), "{frames:?}");
        assert!(
            orphans.iter().any(|(f, w)| !f.crc_ok && f.text == "WXY" && *w == (b_sync, b_end)),
            "{orphans:?}"
        );
    }

    /// A block cut at a bad-parity ETX after `upto`, with junk where its
    /// block check would be: the deframer holds it back as a failure.
    fn held_block(text: &str, upto: char) -> Vec<u8> {
        let mut o = frame_octets(&FrameSpec { text, ..downlink_spec() });
        let at = o.iter().position(|c| c & 0x7F == upto as u8).unwrap();
        o.truncate(at);
        o.push(ETX);
        o.extend([0x31, 0x32]);
        o
    }

    #[test]
    fn held_failures_come_out_oldest_first_across_a_shelf() {
        // A is held at a bad-parity terminator and shelved by a sync inside
        // it; B, started there, is held too and lost to a third sync while
        // A's shelf is open. A is the older block, so it comes out first.
        let sync = |b: &mut Vec<u8>| b.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A]));
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("ABCDEFGH", 'F')));
        bits.extend([1, 0, 1]); // off A's character boundary
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("WXYZ1234", 'Z')));
        bits.extend([0, 1]);
        sync(&mut bits);
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        bits.extend(vec![1u8; 16]);

        let mut d = Deframer::new();
        let (mut frames, mut orphans) = (Vec::new(), Vec::new());
        for (pos, &b) in bits.iter().enumerate() {
            frames.extend(d.push_bit_soft_pos(b, f32::INFINITY, pos as u64));
            orphans.extend(d.take_orphan());
        }
        assert!(frames.iter().any(|f| f.crc_ok && f.text == "TEST MESSAGE"), "{frames:?}");
        let held: Vec<_> = orphans.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(held, ["ABCDE", "WXY"], "{orphans:?}");
    }

    #[test]
    fn a_failure_ending_under_an_open_shelf_comes_out_after_the_older_ones() {
        // As above, but C fails CRC (two flipped bits keep its parity) and
        // A's shelf runs on until it runs away. A and B came first.
        let sync = |b: &mut Vec<u8>| b.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut c = frame_octets(&FrameSpec { text: "QRSTUVWX", ..downlink_spec() });
        let at = c.iter().position(|o| o & 0x7F == b'T').unwrap();
        c[at] ^= 0x03;
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A]));
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("ABCDEFGH", 'F')));
        bits.extend([1, 0, 1]);
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("WXYZ1234", 'Z')));
        bits.extend([0, 1]);
        sync(&mut bits);
        let c_sync = bits.len() as u64 - 1;
        bits.extend(bits_lsb_first(&c));
        bits.extend(vec![1u8; MAX_CHARS * 8 + 64]);

        let mut d = Deframer::new();
        let mut out = Vec::new();
        for (pos, &b) in bits.iter().enumerate() {
            let f = d.push_bit_soft_pos(b, f32::INFINITY, pos as u64);
            // A channel reports orphans ahead of the step's own frame.
            while let Some((o, w)) = d.take_orphan_window() {
                out.push((o, Some(w)));
            }
            out.extend(f.map(|f| (f, None)));
        }
        let texts: Vec<_> = out.iter().map(|(f, _)| f.text.as_str()).collect();
        assert_eq!(texts.first(), Some(&"ABCDE"), "{texts:?}");
        assert_eq!(texts.get(1), Some(&"WXY"), "{texts:?}");
        let c_out = out.iter().position(|(f, _)| f.text.starts_with("QRS")).expect("C is reported");
        assert!(c_out >= 2, "{texts:?}");
        // C keeps its own window for the retry.
        assert_eq!(out[c_out].1.map(|w| w.0), Some(c_sync), "{out:?}");
        assert!(out.iter().all(|(f, _)| !f.crc_ok), "{texts:?}");
    }

    #[test]
    fn the_end_of_input_releases_failures_still_held_behind_a_shelf() {
        // As above, but the input stops while A's shelf is still open: A, B
        // and C all come out, oldest first, once the stream ends.
        let sync = |b: &mut Vec<u8>| b.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut c = frame_octets(&FrameSpec { text: "QRSTUVWX", ..downlink_spec() });
        let at = c.iter().position(|o| o & 0x7F == b'T').unwrap();
        c[at] ^= 0x03;
        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A]));
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("ABCDEFGH", 'F')));
        bits.extend([1, 0, 1]);
        sync(&mut bits);
        bits.extend(bits_lsb_first(&held_block("WXYZ1234", 'Z')));
        bits.extend([0, 1]);
        sync(&mut bits);
        bits.extend(bits_lsb_first(&c));
        bits.extend(vec![1u8; 32]); // far short of the shelf running away

        let mut d = Deframer::new();
        let mut out = Vec::new();
        for (pos, &b) in bits.iter().enumerate() {
            let f = d.push_bit_soft_pos(b, f32::INFINITY, pos as u64);
            out.extend(std::iter::from_fn(|| d.take_orphan()));
            out.extend(f);
        }
        assert!(out.is_empty(), "nothing is out while the shelf is open: {out:?}");
        d.end_stream();
        let texts: Vec<_> = std::iter::from_fn(|| d.take_orphan()).map(|f| f.text).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert_eq!(&texts[..2], ["ABCDE", "WXY"]);
        assert!(texts[2].starts_with("QRS"), "{texts:?}");
        assert!(!d.is_collecting());
    }

    #[test]
    fn a_held_block_repaired_under_a_shelf_is_not_reported_through_the_public_api() {
        // A fails parity and a sync inside it starts B (A is shelved). B
        // hits an early bad-parity ETX (held), then repairs at its real one.
        // The public calls carry no positions: B is one valid frame, and
        // its held partial is not a block heard.
        let clean = frame_octets(&FrameSpec { text: "ABCDEFGHIJKL", ..downlink_spec() });
        let mut b = clean.clone();
        let c_idx = b.iter().skip(HEADER_LEN + 1).position(|&c| c & 0x7F == b'C').unwrap()
            + HEADER_LEN
            + 1;
        b[c_idx] ^= 0x40;
        assert_eq!(b[c_idx], ETX);
        let mut a = frame_octets(&FrameSpec { text: "MNOPQRSTUVWX", ..downlink_spec() });
        a[3] ^= 0x80;

        let mut bits = vec![1u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&a[..8]));
        bits.extend([1, 0, 1]);
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&b));
        bits.extend(vec![1u8; 16]);

        let mut d = Deframer::new();
        let (mut frames, mut orphans) = (Vec::new(), Vec::new());
        for &bit in &bits {
            frames.extend(d.push_bit_soft(bit, f32::INFINITY));
            orphans.extend(d.take_orphan());
        }
        assert!(frames.iter().any(|f| f.crc_ok && f.raw == clean), "{frames:?}");
        assert!(orphans.is_empty(), "{orphans:?}");
    }

    #[test]
    fn emitted_sync_pos_names_the_block_behind_the_frame() {
        let o = frame_octets(&downlink_spec());
        let mut bits = Vec::new();
        let mut syncs = Vec::new();
        for _ in 0..2 {
            bits.extend(vec![1u8; 64]);
            bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
            syncs.push(bits.len() as u64 - 1);
            bits.extend(bits_lsb_first(&o));
        }
        let mut d = Deframer::new();
        let mut got = Vec::new();
        for (pos, &b) in bits.iter().enumerate() {
            if d.push_bit_soft_pos(b, f32::INFINITY, pos as u64).is_some_and(|f| f.crc_ok) {
                got.push(d.emitted_sync_pos());
            }
        }
        assert_eq!(got, syncs);
    }

    #[test]
    fn decodes_inverted_stream() {
        let mut bits = vec![0u8; 64];
        bits.extend(bits_lsb_first(&[0xAB, 0x2A, SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        let inverted: Vec<u8> = bits.iter().map(|b| b ^ 1).collect();
        let frames = run(&inverted);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].text, "TEST MESSAGE");
    }

    #[test]
    fn decodes_textless_uplink() {
        let spec = FrameSpec {
            mode: '2',
            tail: "N471XG",
            ack: Some('5'),
            label: "_\u{7f}",
            block_id: 'A',
            msg_num: None,
            flight: None,
            text: "",
            etb: false,
        };
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&spec)));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.crc_ok);
        assert!(!f.downlink);
        assert_eq!(f.label, "_d");
        assert_eq!(f.ack, Some('5'));
        assert_eq!(f.block_id, Some('A'));
        assert_eq!(f.text, "");
    }

    #[test]
    fn corrupted_frame_fails_crc() {
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut octets = frame_octets(&downlink_spec());
        let text_pos = HEADER_LEN + 2;
        octets[text_pos] ^= 0x05; // corrupt a text char (keep parity rule plausible)
        bits.extend(bits_lsb_first(&octets));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(!frames[0].crc_ok);
    }

    #[test]
    fn corrects_single_bit_error_in_body() {
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut octets = frame_octets(&downlink_spec());
        octets[15] ^= 0x04; // one bit in a text char → parity + CRC both break
        bits.extend(bits_lsb_first(&octets));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.crc_ok, "single-bit error should be repaired");
        assert_eq!(f.fixed_bits, 1);
        assert_eq!(f.parity_errors, 0);
        assert_eq!(f.text, "TEST MESSAGE", "text must be restored");
    }

    #[test]
    fn corrects_two_separate_single_bit_errors() {
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut octets = frame_octets(&downlink_spec());
        octets[2] ^= 0x40; // one bit in the address
        octets[16] ^= 0x01; // one bit in the text
        bits.extend(bits_lsb_first(&octets));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.crc_ok, "two single-bit errors should be repaired");
        assert_eq!(f.fixed_bits, 2);
        assert_eq!(f.tail.as_deref(), Some("N471XG"));
        assert_eq!(f.text, "TEST MESSAGE");
    }

    #[test]
    fn corrects_bit_error_in_bcs() {
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut octets = frame_octets(&downlink_spec());
        let n = octets.len();
        octets[n - 1] ^= 0x10; // flip a bit in the (parity-less) BCS
        bits.extend(bits_lsb_first(&octets));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].fixed_bits, 1);
    }

    #[test]
    fn tolerates_one_bit_error_in_sync() {
        let mut sync = [SYN, SYN, SOH];
        sync[1] ^= 0x20;
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&sync));
        bits.extend(bits_lsb_first(&frame_octets(&downlink_spec())));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].text, "TEST MESSAGE");
    }

    #[test]
    fn etb_marks_more_to_come() {
        let spec = FrameSpec { etb: true, ..downlink_spec() };
        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&frame_octets(&spec)));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert!(frames[0].more_to_come);
    }
    /// Three flipped bits (two in one character, so only one parity error
    /// shows) are beyond the corrector. Its residue sometimes equals a
    /// single-bit syndrome elsewhere in the block; that lookup must not be
    /// believed, or a garbled block would be reported as a good one.
    #[test]
    fn never_miscorrects_three_bit_errors() {
        let clean = frame_octets(&downlink_spec());
        let n = clean.len();
        // Body characters that don't change the framing (not STX, suffix).
        let body: Vec<usize> = (1..n - 3).filter(|&i| i != HEADER_LEN).collect();
        let mut tried = 0;
        for &a in &body {
            for &b in &body {
                if a == b {
                    continue;
                }
                for (x, y, z) in [(0u8, 1u8, 2u8), (2, 5, 0), (3, 4, 6), (1, 6, 5)] {
                    let mut octets = clean.clone();
                    octets[a] ^= (1 << x) | (1 << y); // parity unchanged
                    octets[b] ^= 1 << z; // parity broken
                    let mut bits = vec![1u8; 40];
                    bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
                    bits.extend(bits_lsb_first(&octets));
                    tried += 1;
                    for f in run(&bits) {
                        if f.crc_ok {
                            assert_eq!(f.raw, clean, "miscorrected: a={a} b={b} bits {x},{y},{z}");
                        }
                    }
                }
            }
        }
        assert!(tried > 1000);
    }
    /// One wrong tone decision inverts the data bits after it until the next
    /// one: a stretch of text comes out inverted with valid parity. With the
    /// demod's tone reliabilities the stretch is found and undone.
    #[test]
    fn repairs_stretch_inverted_by_two_tone_errors() {
        let clean = frame_octets(&FrameSpec { text: "SW1 42 GPM GENERAL OPS SMX41-5567-5311", ..downlink_spec() });
        let mut octets = clean.clone();
        // Bits 8*20+3 ..= 8*31+5: two partial characters at the ends, whole
        // (parity-valid) inverted characters between.
        let (from, to) = (8 * 20 + 3, 8 * 31 + 6);
        for i in from..to {
            octets[i / 8] ^= 1 << (i % 8);
        }
        let data = bits_lsb_first(&octets);
        let mut soft = vec![5.0f32; data.len()];
        soft[from] = 0.1;
        soft[to] = 0.2;
        // A few other close calls that are not errors.
        for i in [17, 90, 260, 301] {
            soft[i] = 0.3;
        }

        let mut lead = vec![1u8; 40];
        lead.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        let mut d = Deframer::new();
        let mut frames: Vec<AcarsFrame> = lead.iter().filter_map(|&b| d.push_bit(b)).collect();
        frames.extend(data.iter().zip(&soft).filter_map(|(&b, &s)| d.push_bit_soft(b, s)));
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert!(f.crc_ok, "inverted stretch should be repaired");
        assert_eq!(f.raw, clean);
        assert_eq!(f.text, "SW1 42 GPM GENERAL OPS SMX41-5567-5311");
        assert_eq!(f.fixed_bits, (to - from) as u32);

        // Without reliabilities the same block stays bad.
        let mut bits = lead.clone();
        bits.extend(&data);
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(!frames[0].crc_ok);
    }
    /// A textless block (suffix right after the header) is repaired too,
    /// without slicing past its end.
    #[test]
    fn repairs_textless_block() {
        for etb in [false, true] {
            let clean = frame_octets(&FrameSpec { text: "", msg_num: None, flight: None, block_id: 'A', etb, ..downlink_spec() });
            assert_eq!(clean.len(), HEADER_LEN + 3);
            let mut octets = clean.clone();
            let (from, to) = (8 * 3 + 2, 8 * 7 + 5);
            for i in from..to {
                octets[i / 8] ^= 1 << (i % 8);
            }
            let data = bits_lsb_first(&octets);
            let mut soft = vec![5.0f32; data.len()];
            soft[from] = 0.1;
            soft[to] = 0.2;
            let mut d = Deframer::new();
            let lead: Vec<u8> = [vec![1u8; 40], bits_lsb_first(&[SYN, SYN, SOH])].concat();
            let mut frames: Vec<AcarsFrame> = lead.iter().filter_map(|&b| d.push_bit(b)).collect();
            frames.extend(data.iter().zip(&soft).filter_map(|(&b, &s)| d.push_bit_soft(b, s)));
            assert_eq!(frames.len(), 1);
            assert!(frames[0].crc_ok, "etb={etb}");
            assert_eq!(frames[0].raw, clean);
        }
    }
    /// Garbled blocks with reliabilities: errors the tone repair can't
    /// explain (two stretches plus stray bit flips), with the true stretch
    /// ends and random other bits among the least reliable. A block the
    /// tone repair accepts must be the block that was sent, since it gets
    /// fed. Each block is also decoded without reliabilities, to tell the
    /// tone repair's results from the parity-guided search's.
    #[test]
    fn tone_repair_never_miscorrects_garbled_blocks() {
        let clean = frame_octets(&FrameSpec { text: "SW1 42 GPM GENERAL OPS SMX41-5567-5311", ..downlink_spec() });
        let nbits = clean.len() * 8;
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |m: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % m as u64) as usize
        };
        let lead: Vec<u8> = [vec![1u8; 40], bits_lsb_first(&[SYN, SYN, SOH])].concat();
        let decode = |data: &[u8], soft: &[f32]| {
            let mut d = Deframer::new();
            for &b in &lead {
                d.push_bit(b);
            }
            data.iter().zip(soft).filter_map(|(&b, &s)| d.push_bit_soft(b, s)).next()
        };
        let (mut blocks, mut tone_fixed, mut tone_wrong, mut search_wrong) = (0u32, 0u32, 0u32, 0u32);
        for _ in 0..20_000 {
            let mut octets = clean.clone();
            let mut soft = vec![5.0f32; nbits];
            // Two inverted stretches in the text, ends marked unreliable.
            for _ in 0..2 {
                let a = 8 * (HEADER_LEN + 1) + next(8 * 30);
                let b = (a + 1 + next(120)).min(8 * (clean.len() - 3) - 1);
                for i in a..b {
                    octets[i / 8] ^= 1 << (i % 8);
                }
                soft[a] = 0.1;
                soft[b] = 0.1;
            }
            // Stray flips, and random close calls that are not errors.
            for _ in 0..next(3) {
                let i = 8 * (HEADER_LEN + 1) + next(8 * 35);
                octets[i / 8] ^= 1 << (i % 8);
            }
            for _ in 0..12 {
                soft[next(nbits)] = 0.2;
            }
            let data = bits_lsb_first(&octets);
            let (Some(hard), Some(f)) = (decode(&data, &vec![f32::INFINITY; nbits]), decode(&data, &soft)) else {
                continue;
            };
            blocks += 1;
            if hard.crc_ok {
                // Settled before the tone repair runs: the same frame either way.
                assert_eq!(f.raw, hard.raw);
                search_wrong += (hard.raw != clean) as u32;
            } else if f.crc_ok {
                tone_fixed += 1;
                tone_wrong += (f.raw != clean) as u32;
            }
        }
        // Seen: 20000 blocks, tone repair fixed 98 and got none wrong; the
        // parity-guided search (up to 3 suspects, 512 tries) accepted 94
        // wrong ones, about 1 in 210 of these blocks.
        println!("blocks {blocks}, tone fixed {tone_fixed}, tone wrong {tone_wrong}, search wrong {search_wrong}");
        assert!(blocks > 15_000 && tone_fixed > 0);
        assert_eq!(tone_wrong, 0);
    }

    #[test]
    fn structure_check_rejects_control_bytes_but_not_line_breaks() {
        let ok = frame_octets(&FrameSpec { text: "LINE ONE\r\nLINE TWO\tEND", ..downlink_spec() });
        assert!(valid_acars_structure(&ok));
        let with_parity = |c: u8| if c.count_ones() % 2 == 0 { c | 0x80 } else { c };
        let mut bad_mode = ok.clone();
        bad_mode[0] = with_parity(0x13);
        assert!(!valid_acars_structure(&bad_mode));
        let mut bad_text = ok.clone();
        bad_text[HEADER_LEN + 12] = with_parity(0x01);
        assert!(!valid_acars_structure(&bad_text));
    }

    #[test]
    fn soft_chase_repairs_five_bad_parity_chars() {
        let clean = frame_octets(&FrameSpec { text: "POSN41530W076562,REBBL,213000,360", ..downlink_spec() });
        let mut octets = clean.clone();
        let flips = [(2usize, 1u8), (7, 5), (15, 2), (24, 6), (33, 0)];
        for &(byte, bit) in &flips {
            octets[byte] ^= 1 << bit;
        }
        let data = bits_lsb_first(&octets);
        let mut soft = vec![5.0f32; data.len()];
        for &(byte, bit) in &flips {
            soft[byte * 8 + bit as usize] = 0.2;
            soft[byte * 8 + ((bit + 3) % 8) as usize] = 0.5;
        }
        let lead: Vec<u8> = [vec![1u8; 40], bits_lsb_first(&[SYN, SYN, SOH])].concat();
        let mut d = Deframer::new();
        for &b in &lead {
            d.push_bit(b);
        }
        let frames: Vec<AcarsFrame> =
            data.iter().zip(&soft).filter_map(|(&b, &s)| d.push_bit_soft(b, s)).collect();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].raw, clean);
        assert_eq!(frames[0].fixed_bits, 5);
    }

    #[test]
    fn soft_chase_keeps_the_least_costly_repair_not_the_first_found() {
        // Eight bad-parity characters where two repairs restore the CRC and
        // the structure: the counter order reaches a costly one that turns
        // four `A`s into `B`s before the cheap one that restores the block.
        let text = "A".repeat(100);
        let clean = frame_octets(&FrameSpec { label: "H1", text: &text, ..downlink_spec() });
        let sus = [35usize, 50, 58, 78, 88, 89, 103, 108];
        let mut chars = clean.clone();
        let mut soft = vec![5.0f32; chars.len() * 8];
        for (j, &idx) in sus.iter().enumerate() {
            chars[idx] ^= if idx == 58 { 1 << 1 } else { 1 };
            soft[idx * 8] = 0.1;
            soft[idx * 8 + 1] = if j == 2 { 0.2 } else { 2.0 };
            for bit in 2..8 {
                soft[idx * 8 + bit] = 5.0 - 0.1 * j as f32;
            }
        }
        let suspects: Vec<usize> =
            (0..chars.len() - 2).filter(|&i| chars[i].count_ones().is_multiple_of(2)).collect();
        assert_eq!(suspects, sus);
        assert_eq!(correct_soft_chase(&mut chars, &suspects, &soft), Some(8));
        assert_eq!(chars, clean, "the cheapest repair is the transmitted block");
    }

    #[test]
    fn soft_chase_repairs_two_errors_in_same_char_and_bcs_plus_body() {
        let clean = frame_octets(&downlink_spec());
        let lead: Vec<u8> = [vec![1u8; 40], bits_lsb_first(&[SYN, SYN, SOH])].concat();

        // 1) Two errors in the same body char (odd parity preserved).
        let mut octets = clean.clone();
        let bi = HEADER_LEN + 3;
        octets[bi] ^= (1 << 1) | (1 << 5);
        let data = bits_lsb_first(&octets);
        let mut soft = vec![5.0f32; data.len()];
        soft[bi * 8 + 1] = 0.2;
        soft[bi * 8 + 5] = 0.3;
        let mut d = Deframer::new();
        for &b in &lead {
            d.push_bit(b);
        }
        let frames: Vec<AcarsFrame> =
            data.iter().zip(&soft).filter_map(|(&b, &s)| d.push_bit_soft(b, s)).collect();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].raw, clean);
        assert_eq!(frames[0].fixed_bits, 2);

        // 2) One body error + one BCS error.
        let mut octets2 = clean.clone();
        let n = octets2.len();
        octets2[3] ^= 1 << 4;
        octets2[n - 1] ^= 1 << 2;
        let data2 = bits_lsb_first(&octets2);
        let mut soft2 = vec![5.0f32; data2.len()];
        soft2[3 * 8 + 4] = 0.25;
        soft2[(n - 1) * 8 + 2] = 0.2;
        let mut d2 = Deframer::new();
        for &b in &lead {
            d2.push_bit(b);
        }
        let frames2: Vec<AcarsFrame> =
            data2.iter().zip(&soft2).filter_map(|(&b, &s)| d2.push_bit_soft(b, s)).collect();
        assert_eq!(frames2.len(), 1);
        assert!(frames2[0].crc_ok);
        assert_eq!(frames2[0].raw, clean);
        assert_eq!(frames2[0].fixed_bits, 2);
    }

    #[test]
    fn early_bad_parity_etx_continues_to_real_suffix() {
        // Flip a payload byte into ETX (0x03) with even parity (0x03 has 2 ones):
        // deframer must see CRC fail on the bad-parity ETX, keep collecting,
        // and recover the full block at the real ETX.
        let clean = frame_octets(&FrameSpec { text: "ABCDEFGHIJKL", ..downlink_spec() });
        let mut octets = clean.clone();
        // Turn the payload's 'C' (0x43, odd parity) into ETX (0x03, even
        // parity) with one bit flip.
        let c_idx = clean[HEADER_LEN + 1..clean.len() - 3]
            .iter()
            .position(|&b| (b & 0x7F) == b'C')
            .unwrap()
            + HEADER_LEN
            + 1;
        octets[c_idx] ^= 0x40;
        assert_eq!(octets[c_idx] & 0x7F, ETX);
        assert_eq!(octets[c_idx].count_ones() % 2, 0);

        let mut bits = vec![1u8; 40];
        bits.extend(bits_lsb_first(&[SYN, SYN, SOH]));
        bits.extend(bits_lsb_first(&octets));
        let frames = run(&bits);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].crc_ok);
        assert_eq!(frames[0].raw, clean);
    }
}
