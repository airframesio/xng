//! Native Motorola **FLEX** / FLEX-NEXT radio-paging decode core for xng.
//!
//! FLEX is a one-way paging air interface: binary (2-level) FSK at 1600 bps
//! (with 4-level 3200/6400 bps variants), structured into 1.875-second
//! **frames**. Each frame opens with **Sync 1** (BS1 dotting | A | B | inverted
//! A, where B = `0xA6C6AAAA`), a BCH-protected **Frame Information Word**, then
//! **Sync 2**, then 11 blocks of 8 words (= 88 32-bit words / "phase"). Every
//! word is a BCH(31,21) codeword plus an even-parity bit. The first data word
//! is the **Block Information Word** giving the address- and vector-field
//! offsets; address words carry capcodes; each address word's **Vector
//! Information Word** selects the page type (tone / numeric / alphanumeric /
//! …); message words carry the body (7-bit alphanumeric or 4-bit numeric).
//!
//! This crate splits like the sibling [`xng_mode_pocsag`] paging mode:
//!
//! - [`bch`] — BCH(31,21) syndrome correction + even parity (per-word integrity
//!   layer), generator `g(x)=x^10+x^9+x^8+x^6+x^5+x^3+1` (0x769). Spec-anchored.
//! - [`frame`] — FIW / BIW parsing, short+long capcode decode, VIW page-type,
//!   and alphanumeric / numeric body decode. Spec-anchored.
//! - [`demod`] — 2-FSK NRZ frequency-discriminator demod + Sync 1 hunt, **plus**
//!   a 4-level FSK symbol slicer (Gardner timing), the per-rate Sync 1 A-code
//!   mode resolver, the 4-level symbol→dibit Gray map, and the A/B/C/D phase
//!   de-interleave for the 3200 / 6400 bps modes.
//! - [`modulate`] — 2-FSK and 4-FSK waveform synthesis used ONLY by the
//!   synthetic modulate→AWGN→demod BER tests.
//!
//! [`FlexChannelDecoder`] is the channelized IQ entry point (mirrors the POCSAG
//! template): it owns an [`xng_dsp::Ddc`] that mixes a wideband capture by
//! `freq_offset_hz` and decimates to [`CHANNEL_RATE`], runs the FSK demod at the
//! configured baud, hunts Sync 1, then BCH-corrects and decodes the frame into
//! [`FlexFrame`]s. [`to_message`] normalizes those into the [`xng_types`] form.
//!
//! VERIFICATION: the DECODE/framing core (BCH, FIW/BIW/VIW layout, capcode,
//! text tables) is validated against hand-constructed, spec-cited words — NOT
//! against the modulator. The DEMOD front end is validated by a synthetic
//! modulate→complex-AWGN→demod BER measurement (`demod_*_synth_iq`), reported as
//! synthetic; no off-air FLEX IQ is available.
//!
//! SCOPE / skip-don't-fake: this core implements **1600 bps 2-level FSK** and
//! **3200 / 6400 bps 4-level FSK** (1600 sym/s → Phases A,B; 3200 sym/s →
//! Phases A,B,C,D), with **alphanumeric, numeric, and tone** pages and **short +
//! long capcodes**, plus FIW frame/cycle numbers. The 3200-bps **2-level** mode
//! (3200 sym/s, A-code `0x7B18`, Phases A,C) is recognized by the A-code table
//! but NOT decoded; advanced vector types (secure, binary, special/numbered
//! numeric beyond table decode) are not implemented. On the live (auto) path
//! [`FlexChannelDecoder`] joins alphanumeric pages split across frames (by the
//! message header's fragment number and continued flag) and expands group
//! messages (short instruction temporary-address assignments) — see
//! docs/notes/FLEX.md.

pub mod bch;
pub mod demod;
pub mod frame;
pub mod modulate;

use chrono::Utc;
use frame::PageType;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Internal demod sample rate, 64 kS/s = 40·1600. A whole number of samples per
/// bit at 1600 Bd, comfortably carrying the ±4.8 kHz FSK deviation (Nyquist
/// 32 kHz).
pub const CHANNEL_RATE: f64 = 64_000.0;

/// One-sided DDC passband: passes both ±4.8 kHz FSK tones plus realistic
/// carrier tuning offset, while staying well inside the channel rate.
pub const CHANNEL_PASSBAND_HZ: f64 = 9_000.0;

/// Maximum bit errors tolerated when matching the 32-bit Sync 1 marker.
const SYNC_MAX_ERR: u32 = 3;

/// One fully decoded FLEX page.
#[derive(Debug, Clone, PartialEq)]
pub struct FlexFrame {
    /// Pager capcode (short or long address form).
    pub capcode: u32,
    /// True for the long (two-word) address form.
    pub long_address: bool,
    /// FLEX cycle number (0..=14) from the Frame Information Word.
    pub cycle: u8,
    /// FLEX frame number (0..=127) from the Frame Information Word.
    pub frame: u8,
    /// Baud the frame was decoded at.
    pub baud: u32,
    /// Message class: `"alpha"`, `"numeric"`, or `"tone"`.
    pub kind: FlexKind,
    /// Underlying FLEX page (vector) type.
    pub page_type: PageType,
    /// Decoded message text (empty for a tone-only page).
    pub text: String,
    /// Number of BCH-corrected bit errors across the words of this page.
    pub fec_corrected: u32,
    /// The raw 32-bit words (FIW + address + vector + message) this frame
    /// decoded from, big-endian bytes, for re-decoding / provenance.
    pub raw: Vec<u8>,
    /// The alphanumeric message header, when the page carried one (off-air
    /// alpha pages): fragment number, continued flag, message number and
    /// whether the 10-bit fragment check matched.
    pub header: Option<AlphaHeader>,
    /// Fragments joined into this page (1 for a page sent whole).
    pub fragments: u8,
    /// A fragment of this page never arrived (head or tail missing).
    pub incomplete: bool,
    /// For a group message (sent to a temporary address): the pagers a short
    /// instruction assigned to that address.
    pub group: Vec<u32>,
    /// A short instruction (temporary address assignment) this page carried.
    /// The channel decoder consumes these; they are not emitted as pages.
    pub instruction: Option<ShortInstruction>,
}

/// Header word of a real FLEX alphanumeric message (the first word its vector
/// points at).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlphaHeader {
    /// The 10-bit fragment check matched: the ones' complement of the sum of
    /// the message words' bytes (21-bit words as 8 + 8 + 5 bits, the header's
    /// own check field taken as zero). Holds on every page of the multimon-ng
    /// P2000 recording.
    pub check_ok: bool,
    /// More fragments follow in a later frame.
    pub continued: bool,
    /// Fragment number: 3 on the first (or only) fragment, then 0, 1, 2, 0, ...
    /// Only the first fragment carries the signature character.
    pub fragment: u8,
    /// Message number (0..=63).
    pub number: u8,
}

/// A short instruction vector: instruction 0 assigns a temporary address to
/// the pager and names the frame the group message will come in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortInstruction {
    /// Temporary address slot 0..=15 (capcode 2029568 + slot).
    pub temp: u8,
    /// Frame (0..=127) the group message is sent in.
    pub frame: u8,
}

/// FLEX message class (the bus `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexKind {
    /// Alphanumeric paging (7-bit ASCII).
    Alpha,
    /// Numeric paging (4-bit digits).
    Numeric,
    /// Tone-only / signalling page (no message body).
    Tone,
}

impl FlexKind {
    /// The bus `kind` string emitted in [`MessageBody::Flex`].
    pub fn as_str(self) -> &'static str {
        match self {
            FlexKind::Alpha => "alpha",
            FlexKind::Numeric => "numeric",
            FlexKind::Tone => "tone",
        }
    }

    fn from_page_type(t: PageType) -> Self {
        match t.kind_str() {
            "alpha" => FlexKind::Alpha,
            "numeric" => FlexKind::Numeric,
            _ => FlexKind::Tone,
        }
    }
}

/// Decode all FLEX frames found in a recovered, sync-aligned bit history.
///
/// `bits` is the raw demod bit stream (any polarity). This finds the Sync 1
/// marker, fixes polarity, parses the FIW, then reads the 88-word phase, walks
/// the BIW → address → vector → message structure, and emits one [`FlexFrame`]
/// per address that carried a page.
pub fn decode_bits(bits: &[u8], baud: u32) -> Vec<FlexFrame> {
    decode_bits_inner(bits, baud, false)
}

/// As [`decode_bits`], but `offair` selects the real-FLEX alpha header/signature
/// handling (see [`decode_alpha_offair`]) for live channel decoding; the public
/// [`decode_bits`] keeps the synthetic spec layout (text begins at the vector's
/// first message word, no header) for the modulate→demod / hand-built-frame tests.
fn decode_bits_inner(bits: &[u8], baud: u32, offair: bool) -> Vec<FlexFrame> {
    let mut out = Vec::new();
    let mut search_from = 0usize;
    while let Some((sync_off, inverted)) = demod::find_sync(&bits[search_from..], SYNC_MAX_ERR) {
        // FLEX Sync 1 = AAAA(16) : marker(32) : inverted-A(16); after locking
        // the 32-bit marker we step past it and the trailing 16-bit C field to
        // reach the FIW.
        let abs = search_from + sync_off;
        // A-code GATE: the 16 bits before the marker are the per-rate A-code.
        // The 1600-bps 2-level path must only decode a Sync 1 whose A-code is a
        // **1600 sym/s 2-level** mode — otherwise a 4-level (3200/6400) burst,
        // whose Sync 1 is still 2-level @ 1600 and so matches the marker here,
        // would be mis-decoded as 1600 (the historical garbage bug). This makes
        // the auto-detect lanes self-gating on the A-code.
        if abs >= 16 && !a_code_is_1600_2level(bits, abs, inverted) {
            let advance = (sync_off + 32).max(32);
            if search_from + advance >= bits.len() {
                break;
            }
            search_from += advance;
            continue;
        }
        let fiw_pos = abs + 32 + 16; // marker + 16-bit inverted-A
        let frame = decode_frame(bits, fiw_pos, inverted, baud, offair);
        let consumed = 32 + 16 + (1 + frame::WORDS_PER_PHASE) * 32;
        out.extend(frame);
        let advance = (sync_off + consumed).max(32);
        if search_from + advance >= bits.len() {
            break;
        }
        search_from += advance;
    }
    out
}

/// Read the 16-bit Sync-1 A-code (the 16 bits ending right before the 32-bit
/// marker at `marker_pos`, MSB-first) and test whether it resolves to a 1600
/// sym/s **2-level** mode. `inverted` flips polarity to match the sync lock.
fn a_code_is_1600_2level(bits: &[u8], marker_pos: usize, inverted: bool) -> bool {
    let mut a = 0u16;
    for &b in &bits[marker_pos - 16..marker_pos] {
        let bit = if inverted { b ^ 1 } else { b };
        a = (a << 1) | (bit as u16 & 1);
    }
    matches!(
        demod::FlexMode::from_a_code(a, SYNC_MAX_ERR),
        Some(m) if m.sym_rate == 1600 && m.levels == 2
    )
}

/// Decode all FLEX frames found in a 4-level **symbol** stream (0..=3).
///
/// This is the 4-FSK counterpart of [`decode_bits`]. It hunts the 64-bit Sync 1
/// (whose 16-bit A-code selects the on-air mode — must be a 4-level mode, i.e.
/// 3200 or 6400 information bps), reads the shared 32-bit FIW at the symbol
/// rate, skips Sync 2, then de-interleaves the 1760 ms DATA section into the
/// mode's phase buffers (A,B or A,B,C,D) and decodes each phase through the same
/// BIW → address → vector → message core as the 1600-bps path.
///
/// `expected_baud` is the information bit rate the channel was opened at (3200
/// or 6400); a sync whose A-code resolves to a different rate is skipped so a
/// 6400-channel does not mis-decode a 3200 burst.
pub fn decode_symbols(syms: &[u8], expected_baud: u32) -> Vec<FlexFrame> {
    decode_symbols_inner(syms, expected_baud, false)
}

/// As [`decode_symbols`], but `offair` selects the real-FLEX alpha
/// header/signature handling for live single-rate 4-level channels (e.g. the
/// 3200-bps 929.9375 channel). The public [`decode_symbols`] keeps the synthetic
/// spec layout for the hand-built 4-FSK frame tests.
fn decode_symbols_inner(syms: &[u8], expected_baud: u32, offair: bool) -> Vec<FlexFrame> {
    let mut out = Vec::new();
    // Sync hunt operates on the per-symbol sync bit (sym<2).
    let sync_bits: Vec<u8> = syms.iter().map(|&s| demod::symbol_sync_bit(s)).collect();

    let mut search_from = 0usize;
    while let Some((sync_off, inverted, mode)) =
        demod::find_sync_mode(&sync_bits[search_from..], SYNC_MAX_ERR)
    {
        let abs = search_from + sync_off;
        // Only accept syncs matching the channel's configured rate.
        if mode.baud() != expected_baud {
            search_from = abs + 64;
            if search_from + 64 >= sync_bits.len() {
                break;
            }
            continue;
        }

        // Sync-1 spans 64 symbols. Then 16 dotting symbols, then 32 FIW symbols
        // (multimon-ng: read_2fsk starts at fiwcount>=16, decodes at 48), then
        // Sync-2 (25 ms = 40 symbols @1600 sym/s, 80 @3200), then DATA.
        let fiw_start = abs + 64 + 16;
        let data_start = abs + 64 + 48 + sync2_symbols(mode.sym_rate);
        let n_data = demod::data_symbols(mode.sym_rate);
        if data_start + n_data > syms.len() {
            break;
        }

        // --- FIW: 32 symbols at the symbol rate, bit_a only (sym>1). ---
        if let Some((fiw_word, fiw_fix)) =
            read_fiw_symbols(&syms[fiw_start..fiw_start + 32], inverted)
        {
            let data = &syms[data_start..data_start + n_data];
            let phases = demod::deinterleave_phases(data, mode, inverted);
            for phase in &phases {
                let mut words = Vec::with_capacity(frame::WORDS_PER_PHASE);
                let mut fixes = Vec::with_capacity(frame::WORDS_PER_PHASE);
                for &raw in phase {
                    match bch::correct(raw) {
                        Some((w, fix)) => {
                            words.push(w & 0x001F_FFFF);
                            fixes.push(fix);
                        }
                        None => {
                            words.push(0);
                            fixes.push(0);
                        }
                    }
                }
                let mut frames = decode_phase_inner(
                    fiw_word,
                    fiw_fix,
                    &words,
                    &fixes,
                    expected_baud,
                    offair,
                );
                out.append(&mut frames);
            }
        }

        let advance = sync_off + 64 + 48 + sync2_symbols(mode.sym_rate) + n_data;
        if search_from + advance >= syms.len() {
            break;
        }
        search_from += advance.max(64);
    }
    out
}

/// Sync-2 length in symbols: 25 ms at the symbol rate.
/// (multimon-ng: "25 ms = 40 bits @ 1600 bps, 80 @ 3200 bps".)
fn sync2_symbols(sym_rate: u32) -> usize {
    (sym_rate as usize) * 25 / 1000
}

/// Read the 32-symbol FIW: each symbol contributes one bit via `sym>1`
/// (multimon-ng `read_2fsk`: `(*dat>>1) | ((sym>1)?0x80000000:0)`), shifted in
/// MSB-first so the first symbol lands at bit 0 after 32 shifts. Returns the
/// BCH-corrected FIW word + bits flipped, or `None` if uncorrectable.
fn read_fiw_symbols(syms: &[u8], inverted: bool) -> Option<(u32, u32)> {
    if syms.len() < 32 {
        return None;
    }
    let mut dat = 0u32;
    for &raw in &syms[..32] {
        let sym = if inverted { 3 - raw.min(3) } else { raw };
        dat = (dat >> 1) | (if sym > 1 { 0x8000_0000 } else { 0 });
    }
    bch::correct(dat)
}

/// Read a u32 FLEX word at bit `pos`, applying polarity inversion, returning the
/// BCH-corrected value + bits flipped, or `None` if uncorrectable / short.
fn read_word(bits: &[u8], pos: usize, inverted: bool) -> Option<(u32, u32)> {
    let mut w = demod::word_at_lsb(bits, pos)?;
    if inverted {
        w = !w;
    }
    bch::correct(w)
}

/// Decode one FLEX frame: FIW at `fiw_pos`, then the 88-word phase right after.
fn decode_frame(
    bits: &[u8],
    fiw_pos: usize,
    inverted: bool,
    baud: u32,
    offair: bool,
) -> Vec<FlexFrame> {
    // --- Frame Information Word ---
    let Some((fiw_word, fiw_fix)) = read_word(bits, fiw_pos, inverted) else {
        return Vec::new();
    };

    // --- 88-word phase, beginning right after the FIW ---
    let phase_start = fiw_pos + 32;
    let mut words = Vec::with_capacity(frame::WORDS_PER_PHASE);
    let mut fixes = Vec::with_capacity(frame::WORDS_PER_PHASE);
    for k in 0..frame::WORDS_PER_PHASE {
        match read_word(bits, phase_start + k * 32, inverted) {
            Some((w, fix)) => {
                words.push(w);
                fixes.push(fix);
            }
            None => {
                // Unreadable word; push a sentinel so indices stay aligned.
                words.push(0);
                fixes.push(0);
            }
        }
    }
    decode_phase_inner(fiw_word, fiw_fix, &words, &fixes, baud, offair)
}

/// Fraction of `s` that is printable ASCII (incl. space / newline / CR / tab).
/// An empty string is treated as fully printable (tone pages have no body).
fn printable_ratio(s: &str) -> f64 {
    let total = s.chars().count();
    if total == 0 {
        return 1.0;
    }
    let ok = s
        .chars()
        .filter(|&c| c == '\n' || c == '\r' || c == '\t' || (' '..='~').contains(&c))
        .count();
    ok as f64 / total as f64
}

/// Minimum printable-ASCII fraction for an alpha/binary page body to be emitted.
/// Genuine FLEX alpha pages are essentially all printable; a body below this is
/// a slicer/BCH-false-correct misread of fill/noise and is DROPPED, not guessed.
const MIN_ALPHA_PRINTABLE: f64 = 0.90;

/// Minimum fraction of a numeric body that must be actual digits (0–9). The FLEX
/// numeric table maps every 4-bit value to *some* glyph, so a fill/noise body
/// "decodes" to a printable string of mostly `[ ] U -` filler; a real numeric
/// page is digit-dominant.
const MIN_NUMERIC_DIGITS: f64 = 0.60;

/// Maximum total BCH corrections (FIW + address + vector + message words)
/// tolerated. Real pages correct a handful of bits at most; the garbage frames
/// false-correct fill into plausible words at 15–30 corrections.
const MAX_PAGE_FEC: u32 = 12;

/// Stricter BCH-correction cap for the off-air decode-directed path. Its symbol
/// search manufactures structurally-valid words from fill/noise, and those carry
/// HIGH correction counts; a genuine page recovered at the true timing corrects
/// almost nothing. Holding the manufacturing path to ≤4 total flips suppresses
/// the noise pages while leaving cleanly-recovered real pages.
const MAX_OFFAIR_PAGE_FEC: u32 = 4;

/// Fraction of a numeric body that is ASCII digits.
fn digit_ratio(s: &str) -> f64 {
    let total = s.chars().count();
    if total == 0 {
        return 0.0;
    }
    let d = s.chars().filter(|c| c.is_ascii_digit()).count();
    d as f64 / total as f64
}

/// Fraction of `s` that is **not** an ordinary message character. Ordinary =
/// letters, digits, spaces, the embedded line breaks `\n`/`\r`, and the
/// punctuation that real pages routinely carry (sentence/URL/ID punctuation).
/// Random-ASCII garble (a BCH-false-correct of fill/noise) is dominated by the
/// rarer symbols left out of this set (`^ > < ? \\ ~ { } |` backtick …), so its
/// junk fraction is high while genuine text scores ~0.
fn junk_ratio(s: &str) -> f64 {
    let total = s.chars().count();
    if total == 0 {
        return 0.0;
    }
    let ordinary = s
        .chars()
        .filter(|&c| {
            c.is_ascii_alphanumeric()
                || c == ' '
                || c == '\n'
                || c == '\r'
                || ".,:;/#-+*&%$@!?()[]'\"".contains(c)
        })
        .count();
    1.0 - ordinary as f64 / total as f64
}

/// Maximum overall junk-character fraction tolerated in a live alpha body. Real
/// pages score ~0; a fully-garbled random-ASCII page scores well above this.
const MAX_ALPHA_JUNK: f64 = 0.15;

/// A live alpha body that is long, carries NO word-separating space, AND has any
/// junk punctuation at all is structureless random ASCII, not human text. Real
/// no-space tokens (URLs, IDs) score 0 junk and survive; a multi-word message has
/// spaces and survives. Below this length a body is too short to judge by
/// structure, so it is left to the printable-ratio + junk-ratio checks.
const MIN_STRUCTURELESS_LEN: usize = 16;
const MAX_STRUCTURELESS_JUNK: f64 = 0.05;

/// True iff a LIVE alpha body reads as random-ASCII garble rather than human
/// text. Two independent tells, either of which condemns the page:
///   1. overall junk-character fraction over [`MAX_ALPHA_JUNK`];
///   2. a long body with NO space and more than [`MAX_STRUCTURELESS_JUNK`] junk
///      (structureless — words run together with scattered odd symbols).
fn alpha_is_garble(text: &str) -> bool {
    // A non-whitespace control char never appears in a genuine alpha page — a
    // BCH-false-correct that lands on e.g. 0x05 reveals itself this way.
    if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return true;
    }
    let junk = junk_ratio(text);
    if junk > MAX_ALPHA_JUNK {
        return true;
    }
    let len = text.chars().count();
    let has_space = text.chars().any(|c| c == ' ');
    if len >= MIN_STRUCTURELESS_LEN && !has_space && junk > MAX_STRUCTURELESS_JUNK {
        return true;
    }
    // Random-data tell: a spaceless body whose letters/digits shatter into many
    // short upper/lower/digit runs (avg run < 3 alnum chars) is machine garble —
    // a BCH-false-correct of fill/noise. A genuine no-space token (phone, long
    // ID, URL host, hex serial) runs in long same-class spans (one digit run, a
    // word, …). Spaced human text is exempt; bodies under 10 alnum are unjudged.
    if !has_space {
        let (mut runs, mut alnum, mut prev) = (0usize, 0usize, None::<u8>);
        for c in text.chars() {
            let cls = if c.is_ascii_digit() {
                Some(0)
            } else if c.is_ascii_uppercase() {
                Some(1)
            } else if c.is_ascii_lowercase() {
                Some(2)
            } else {
                None // a symbol breaks the current run
            };
            if let Some(k) = cls {
                alnum += 1;
                if prev != Some(k) {
                    runs += 1;
                }
            }
            prev = cls;
        }
        if alnum >= 10 && runs * 3 > alnum {
            return true;
        }
    }
    false
}

/// Decide whether a fully-decoded page is trustworthy enough to emit, applying
/// the shared garbage-rejection gate: sane capcode, clean BCH, and validated
/// body content. `offair` selects the stricter rules for the off-air 4-level
/// decode-directed recovery, whose symbol search can *manufacture* a
/// structurally-valid address + VIW out of fill/noise — so a page from that path
/// must carry a real, content-validated MESSAGE BODY (a long printable-ASCII
/// alpha run or a digit-dominant numeric run) to be believed. A bodyless
/// tone-only page has no content to validate and is therefore NOT emitted from
/// the off-air path (it remains valid on the synthetic / 1600-bit and single-rate
/// symbol paths, where words are demodulated directly rather than searched).
fn page_is_trustworthy(capcode: u32, kind: FlexKind, text: &str, fec: u32, offair: bool) -> bool {
    if !frame::capcode_in_range(capcode) {
        return false;
    }
    let fec_cap = if offair {
        MAX_OFFAIR_PAGE_FEC
    } else {
        MAX_PAGE_FEC
    };
    if fec > fec_cap {
        return false;
    }
    match kind {
        FlexKind::Alpha => {
            if printable_ratio(text) < MIN_ALPHA_PRINTABLE {
                return false;
            }
            // The off-air search can fake a few printable chars; require a real
            // run before trusting it.
            if offair && text.chars().filter(|c| !c.is_control()).count() < 6 {
                return false;
            }
            // Live pages that survive the printable gate but read as random-ASCII
            // garble (no word structure / heavy odd punctuation) are dropped.
            if offair && alpha_is_garble(text) {
                return false;
            }
            true
        }
        FlexKind::Numeric => {
            // Numeric bodies always "look" printable; gate on digit dominance.
            !offair || digit_ratio(text) >= MIN_NUMERIC_DIGITS
        }
        FlexKind::Tone => {
            // A bodyless page is unverifiable; the manufacturing off-air path
            // must not emit it.
            !offair
        }
    }
}

/// Validate the FIW + BIW that frame the phase. Returns `Some((aoff, voff))` if
/// the frame structure is sane enough to walk, else `None` (drop the phase).
///
/// Gates (multimon-ng `decode_fiw` / `decode_biw` + idle handling): the FIW
/// mod-16 checksum must verify, and the BIW address/vector offsets must satisfy
/// `1 ≤ aoff ≤ voff ≤ 88` with `voff` inside the phase.
fn phase_frame_bounds(
    fiw: &frame::Fiw,
    biw: &frame::Biw,
    n_words: usize,
) -> Option<(usize, usize)> {
    if !fiw.checksum_ok {
        return None;
    }
    let aoff = biw.address_offset;
    let voff = biw.vector_offset;
    if aoff == 0 || voff == 0 || aoff > voff || voff > n_words {
        return None;
    }
    Some((aoff, voff))
}

/// Read a VIW's message-start / length fields, validating they point inside the
/// phase. Returns `Some((mw_start, len))` or `None` if the VIW is invalid
/// (multimon-ng: reject `mw1 == 0`, `mw1 > 87`, or a body running past word 88).
fn viw_message_window(viw: u32, n_words: usize) -> Option<(usize, usize)> {
    let mw1 = ((viw >> 7) & 0x7F) as usize;
    let len = ((viw >> 14) & 0x7F) as usize;
    if mw1 == 0 || mw1 >= n_words || mw1.saturating_add(len) > n_words {
        return None;
    }
    Some((mw1, len))
}

/// Shared phase walker, the decode core for every path: the 1600-bps 2-FSK
/// bit-stream ([`decode_frame`]), the 4-FSK de-interleaved phases
/// ([`decode_symbols`]), and the off-air recovery ([`decode_recovered_frames`]).
/// Each produces a corrected FIW + 88 corrected words, so the BIW → address →
/// vector → message walk lives here. Emits only pages that pass
/// [`page_is_trustworthy`]; idle/fill address words are skipped. `offair` selects
/// the real-FLEX alpha header/signature body decode ([`decode_alpha_offair`])
/// over the synthetic spec layout ([`frame::decode_alpha`]).
fn decode_phase_inner(
    fiw_word: u32,
    fiw_fix: u32,
    words: &[u32],
    fixes: &[u32],
    baud: u32,
    offair: bool,
) -> Vec<FlexFrame> {
    let mut out = Vec::new();
    if words.is_empty() {
        return out;
    }
    let fiw = frame::parse_fiw(fiw_word);
    let biw = frame::parse_biw(words[0]);
    let Some((aoff, voff)) = phase_frame_bounds(&fiw, &biw, words.len()) else {
        return out;
    };

    // Address words run from `aoff` up to (but not including) `voff`.
    let addr_end = voff.min(words.len());
    let mut i = aoff;
    while i < addr_end {
        let aw1 = words[i];
        // Skip idle/fill codewords (all-zeros / all-ones) — not addresses.
        if frame::is_idle_word(aw1) {
            i += 1;
            continue;
        }
        // The vector word for the address at `i` sits at voff + (i - aoff).
        let vidx = voff + (i - aoff);
        if vidx >= words.len() {
            break;
        }
        // Long addresses consume a SECOND word (aw2); supply it (and advance
        // past it) so it is not re-read as another address.
        let aw2 = words.get(i + 1).copied().unwrap_or(0);
        let addr = frame::decode_address(aw1, aw2);
        let consumed = if addr.long { 2 } else { 1 };

        let viw = words[vidx];
        let page_type = PageType::from_viw(viw);

        // FEC budget so far for this page: FIW + address + vector words.
        let mut fec = fiw_fix + fixes[i] + fixes[vidx];
        if addr.long {
            fec += fixes.get(i + 1).copied().unwrap_or(0);
        }
        let mut raw_words = vec![fiw_word, aw1, viw];

        let mut header = None;
        let mut instruction = None;
        let (kind, text, body_ok) = match page_type {
            PageType::ShortInstruction if offair => {
                // Instruction type in bits 7..=9; type 0 = temporary address
                // assignment: frame in bits 10..=16, slot in bits 17..=20.
                if (viw >> 7) & 0x7 == 0 {
                    instruction = Some(ShortInstruction {
                        temp: ((viw >> 17) & 0xF) as u8,
                        frame: ((viw >> 10) & 0x7F) as u8,
                    });
                }
                (FlexKind::Tone, String::new(), true)
            }
            PageType::Tone | PageType::Secure | PageType::ShortInstruction => {
                (FlexKind::Tone, String::new(), true)
            }
            PageType::Alphanumeric | PageType::Binary => {
                match viw_message_window(viw, words.len()) {
                    Some((mw1, len)) => {
                        let body =
                            collect_message(words, fixes, mw1, len, &mut fec, &mut raw_words);
                        let text = if offair {
                            let (t, h) = decode_alpha_offair_full(&body);
                            header = h;
                            t
                        } else {
                            frame::decode_alpha(&body)
                        };
                        (FlexKind::Alpha, text, true)
                    }
                    None => (FlexKind::Alpha, String::new(), false),
                }
            }
            PageType::StandardNumeric | PageType::SpecialNumeric | PageType::NumberedNumeric => {
                match viw_message_window(viw, words.len()) {
                    Some((mw1, len)) => {
                        let body =
                            collect_message(words, fixes, mw1, len, &mut fec, &mut raw_words);
                        (FlexKind::Numeric, frame::decode_numeric(&body), true)
                    }
                    None => (FlexKind::Numeric, String::new(), false),
                }
            }
        };
        // Reconcile: derived kind must match the page-type mapping.
        debug_assert_eq!(kind, FlexKind::from_page_type(page_type));

        let trust = if instruction.is_some() {
            frame::capcode_in_range(addr.capcode) && fec <= MAX_OFFAIR_PAGE_FEC
        } else if let Some(h) = header.filter(|h| h.check_ok) {
            // The fragment check vouches for the body, so a short page or a
            // short continuation fragment is real.
            body_ok
                && frame::capcode_in_range(addr.capcode)
                && fec <= MAX_OFFAIR_PAGE_FEC
                && (!text.is_empty() || h.continued)
                && printable_ratio(&text) >= MIN_ALPHA_PRINTABLE
        } else {
            body_ok && page_is_trustworthy(addr.capcode, kind, &text, fec, offair)
        };
        if trust {
            let raw = raw_words.iter().flat_map(|w| w.to_be_bytes()).collect();
            out.push(FlexFrame {
                capcode: addr.capcode,
                long_address: addr.long,
                cycle: fiw.cycle,
                frame: fiw.frame,
                baud,
                kind,
                page_type,
                text,
                fec_corrected: fec,
                raw,
                header,
                fragments: 1,
                incomplete: false,
                group: Vec::new(),
                instruction,
            });
        }
        i += consumed;
    }
    out
}

/// Decode the off-air 4-level recovered phases produced by
/// [`demod::recover_4level_frames`] into [`FlexFrame`]s.
///
/// `phases` holds the de-interleaved A/B/C/D phase word buffers (raw 32-bit
/// codewords). Each phase is BCH-corrected then walked through the BIW → address
/// → vector → message structure (the off-air alpha body honors the FLEX
/// per-message header word + fragment-flag char that real transmissions carry,
/// which the synthetic spec frames omit — see [`decode_alpha_offair`]).
fn decode_recovered_frames(
    mode: demod::FlexMode,
    fiw: Option<(u32, u32)>,
    phases: &[Vec<u32>],
    baud: u32,
) -> Vec<FlexFrame> {
    let Some((fiw_word, fiw_fix)) = fiw else {
        return Vec::new();
    };
    let _ = mode;
    let mut out = Vec::new();
    for phase in phases {
        let mut words = Vec::with_capacity(frame::WORDS_PER_PHASE);
        let mut fixes = Vec::with_capacity(frame::WORDS_PER_PHASE);
        for &raw in phase {
            match bch::correct(raw) {
                Some((w, fix)) => {
                    words.push(w & 0x001F_FFFF);
                    fixes.push(fix);
                }
                None => {
                    words.push(0);
                    fixes.push(0);
                }
            }
        }
        out.extend(decode_phase_inner(
            fiw_word, fiw_fix, &words, &fixes, baud, true,
        ));
    }
    out
}

/// True for a 7-bit value that is a real, display-text alphanumeric character
/// (printable ASCII, or the line breaks `\n` / `\r` that FLEX pages embed).
/// Used to tell a genuine text character from a header/signature/control byte.
fn is_text_char(ch: u8) -> bool {
    ch == b'\n' || ch == b'\r' || (0x20..=0x7e).contains(&ch)
}

/// Decode a **real-FLEX alphanumeric** message body per the documented FLEX
/// alphanumeric **vector format** — the off-air layout the synthetic spec frames
/// omit. (Clean-room from the published FLEX message structure; NOT a port of any
/// GPL decoder.)
///
/// The codewords the alpha vector points at are, in order:
///
/// 1. a **message header word** — fragment number (bits 11..=12), a
///    message-continued flag (bit 10), the message number (bits 13..=18),
///    retrieval / mail-drop flags (bits 19, 20), and a 10-bit **fragment check**
///    (bits 0..=9). It carries NO display text and is dropped whole;
/// 2. a **signature word** — a 7-bit **signature/checksum** byte in bits 0..=6
///    (NOT display text) plus the message's first **two** text characters in
///    bits 7..=13 and 14..=20;
/// 3. zero or more **content words** — three 7-bit characters each.
///
/// The single spurious leading symbol seen on live alpha pages is exactly that
/// signature byte (and, when the vector points one word early, the header word
/// ahead of it). We therefore drop the message-level header/signature symbol from
/// the START and begin text at the real first character — WITHOUT blindly
/// dropping the first character of every word.
///
/// Robustness: a live `mw1` is observed to point either at the header word or
/// directly at the signature word. We resolve this from content — the signature
/// word's two text characters are real display text, whereas a header word's two
/// "text" positions decode to control/NUL — so a leading word whose kept
/// characters are not display text is treated as the header and skipped.
///
/// The body ends at the first `0x03` (ETX) message terminator; trailing control /
/// pad bytes after it (and any that survive) are trimmed. This also prevents an
/// over-long VIW `len` from bleeding the next message's text into this one.
#[cfg(test)]
fn decode_alpha_offair(words: &[u32]) -> String {
    decode_alpha_offair_full(words).0
}

/// Read `words[0]` as an alphanumeric message header if its fragment check
/// matches the words that follow.
fn parse_alpha_header(words: &[u32]) -> Option<AlphaHeader> {
    let (&hdr, rest) = words.split_first()?;
    if rest.is_empty() {
        return None;
    }
    let bytes = |w: u32| (w & 0xFF) + ((w >> 8) & 0xFF) + ((w >> 16) & 0x1F);
    let hdr = hdr & 0x001F_FFFF;
    let sum: u32 = rest.iter().map(|&w| bytes(w & 0x001F_FFFF)).sum::<u32>() + bytes(hdr & !0x3FF);
    let check_ok = (!sum & 0x3FF) == (hdr & 0x3FF);
    Some(AlphaHeader {
        check_ok,
        continued: (hdr >> 10) & 1 == 1,
        fragment: ((hdr >> 11) & 0x3) as u8,
        number: ((hdr >> 13) & 0x3F) as u8,
    })
}

/// [`decode_alpha_offair`], also returning the message header when the body
/// starts with one. Only the first fragment (number 3) carries the signature
/// character; later fragments are text from their first character.
fn decode_alpha_offair_full(words: &[u32]) -> (String, Option<AlphaHeader>) {
    if words.is_empty() {
        return (String::new(), None);
    }

    // Resolve where the signature word sits. `words[0]` is the first word the
    // vector points at: either the message header (skip whole) or already the
    // signature word. The signature word carries the first two display
    // characters in its upper 14 bits; a header word's upper-14 positions are
    // control/NUL. So if `words[0]`'s two kept characters are NOT both real
    // text, treat `words[0]` as the header and start at `words[1]`.
    let chars_of = |w: u32| {
        let d = w & 0x001F_FFFF;
        [
            (d & 0x7F) as u8,
            ((d >> 7) & 0x7F) as u8,
            ((d >> 14) & 0x7F) as u8,
        ]
    };
    let first = chars_of(words[0]);
    let checked = parse_alpha_header(words).filter(|h| h.check_ok);
    let sig_idx = if checked.is_some() {
        1 // words[0] is a header word whose fragment check matches
    } else if is_text_char(first[1]) && is_text_char(first[2]) {
        0 // words[0] is the signature word (its upper two chars are real text)
    } else {
        1 // words[0] is the header word; the signature word follows
    };
    if sig_idx >= words.len() {
        return (String::new(), None);
    }
    let header = if sig_idx == 1 { parse_alpha_header(words) } else { None };
    // A continuation fragment has no signature character.
    let skip_sig = header.is_none_or(|h| h.fragment == 3);

    let mut out = String::new();
    // ETX (0x03) terminates the message; stop emitting at the first one.
    'outer: for (k, &w) in words[sig_idx..].iter().enumerate() {
        let data = w & 0x001F_FFFF;
        for c in 0..3 {
            // Drop the signature byte: char 0 of the signature word (k == 0,
            // c == 0). It is a checksum symbol, not display text.
            if k == 0 && c == 0 && skip_sig {
                continue;
            }
            let ch = ((data >> (c * 7)) & 0x7F) as u8;
            if ch == 0x03 {
                break 'outer;
            }
            out.push(ch as char);
        }
    }
    // Trim any trailing control / pad bytes (e.g. 0x7F fill after the ETX).
    while matches!(out.chars().last(), Some(c) if !is_text_char(c as u8) || c == '\u{7f}') {
        out.pop();
    }
    (out, header)
}

/// Gather the message-word data fields for a page body, summing FEC and raw.
fn collect_message(
    words: &[u32],
    fixes: &[u32],
    start: usize,
    len: usize,
    fec: &mut u32,
    raw_words: &mut Vec<u32>,
) -> Vec<u32> {
    let mut body = Vec::new();
    let end = start.saturating_add(len).min(words.len());
    for w in start..end {
        body.push(words[w]);
        *fec += fixes[w];
        raw_words.push(words[w]);
    }
    body
}

/// Drop all but the last `n` items.
fn keep_last<T>(v: &mut Vec<T>, n: usize) {
    v.drain(..v.len().saturating_sub(n));
}

/// One full demod+decode lane for a single FLEX information rate.
///
/// A lane owns its own demod (2-level [`demod::FskDemod`] for 1600 bps, or
/// 4-level [`demod::SymbolDemod`] for 3200 / 6400 bps), the recovered
/// bit/symbol stream. `decode_new` scans the newly demodulated tail plus one
/// frame of overlap, returns the frames found there, and then drops everything
/// but that overlap, so a lane's memory doesn't grow while it runs. Sync 1 + the FIW are always 1600 sym/s 2-level on air,
/// but for the 4-level lanes the lane's [`demod::SymbolDemod`] reads them as the
/// outer symbols {0,3}; the lane's `decode_symbols` only accepts a Sync 1 whose
/// **A-code resolves to this lane's rate**, so a 3200-sym/s burst never decodes
/// in the 1600-sym/s lane and vice-versa.
struct Lane {
    /// Resolved on-air mode (symbol rate + levels) for this lane's baud.
    mode: demod::FlexMode,
    /// 2-level NRZ bit demod (1600 bps path).
    bit_demod: Option<demod::FskDemod>,
    /// 4-level single-rate symbol demod (used by FIXED 3200/6400 constructors and
    /// the synthetic modulate→demod tests, where the whole frame is one rate).
    sym_demod: Option<demod::SymbolDemod>,
    baud: u32,
    /// Recovered bits (2-level) or symbols 0..=3 (single-rate 4-level): the
    /// last frame's worth, plus whatever hasn't been scanned yet.
    stream: Vec<u8>,
    /// Off-air two-clock recovery for 4-level (auto path only): real FLEX sends
    /// Sync 1 + FIW at 1600 sym/s and DATA at the mode rate, a transition no
    /// single demod handles — so buffer channel IQ and recover per frame.
    offair_4level: bool,
    /// True for a LIVE off-air lane (the auto-detect path): its alpha bodies carry
    /// the real-FLEX per-message header + signature word, which must be stripped
    /// ([`decode_alpha_offair`]). Fixed-rate lanes (the synthetic modulate→demod
    /// and hand-built-frame tests, whose frames omit the header) stay synthetic.
    live: bool,
    /// Channel IQ for the off-air 4-level lane, kept like `stream`.
    iq: Vec<Complex<f32>>,
    level: f32,
}

impl Lane {
    /// A fixed-rate lane: 2-level NRZ bits, or single-rate 4-level symbols.
    fn new(baud: u32) -> Self {
        Self::build(baud, false, false)
    }

    /// An auto-path lane. The off-air two-clock recovery is needed ONLY for
    /// modes with a sync/data rate transition — 6400 bps (sym_rate 3200): real
    /// FLEX sends Sync 1 + FIW at 1600 sym/s but DATA at 3200 sym/s. The 3200-bps
    /// mode is 1600 sym/s 4-level end-to-end (NO transition), so it demods
    /// cleanly with the single-rate [`demod::SymbolDemod`] — the same path the
    /// fixed 3200 lane uses — which off-air far out-performs the decode-directed
    /// two-clock search (that search over-fits fill/noise and rarely lands a
    /// checksum-clean FIW, so the lane never locks).
    fn new_auto(baud: u32) -> Self {
        let mode = demod::FlexMode::from_baud(baud).expect("validated baud");
        Self::build(baud, mode.levels == 4 && mode.sym_rate != 1600, true)
    }

    fn build(baud: u32, offair_4level: bool, live: bool) -> Self {
        // `baud` is pre-validated by the caller (FlexMode::from_baud).
        let mode = demod::FlexMode::from_baud(baud).expect("validated baud");
        let (bit_demod, sym_demod) = if mode.levels == 2 {
            (Some(demod::FskDemod::new(mode.sym_rate as f64)), None)
        } else if offair_4level {
            (None, None)
        } else {
            (None, Some(demod::SymbolDemod::new(mode.sym_rate as f64)))
        };
        Self {
            mode,
            bit_demod,
            sym_demod,
            baud,
            stream: Vec::new(),
            offair_4level,
            live,
            iq: Vec::new(),
            level: 0.0,
        }
    }

    /// Feed a channel-rate IQ chunk. 2-level / single-rate 4-level lanes demod to
    /// their bit/symbol stream; the off-air 4-level lane buffers the IQ.
    fn feed(&mut self, channel: &[Complex<f32>]) {
        if self.offair_4level {
            for &x in channel {
                self.level += 0.002 * (x.norm_sqr() - self.level);
            }
            self.iq.extend_from_slice(channel);
            return;
        }
        match (&mut self.bit_demod, &mut self.sym_demod) {
            (Some(d), _) => d.process(channel, &mut self.stream),
            (_, Some(d)) => d.process(channel, &mut self.stream),
            _ => unreachable!("lane has neither demod"),
        }
    }

    /// Decode newly available data (with one frame of overlap so a frame
    /// straddling a chunk boundary still completes), then forget what no later
    /// frame can need.
    fn decode_new(&mut self) -> Vec<FlexFrame> {
        if self.offair_4level {
            // Off-air two-clock recovery over the new IQ tail + one frame overlap.
            let mut out = Vec::new();
            for (mode, fiw, phases) in demod::recover_4level_frames(&self.iq, self.baud) {
                out.extend(decode_recovered_frames(mode, fiw, &phases, self.baud));
            }
            keep_last(&mut self.iq, demod::frame_samples(self.mode));
            return out;
        }
        if self.mode.levels == 2 && !self.live {
            let out = decode_bits_inner(&self.stream, self.baud, false);
            keep_last(&mut self.stream, 32 + 16 + (1 + frame::WORDS_PER_PHASE) * 32);
            return out;
        }
        let out = if self.mode.levels == 2 {
            // Real 2-level FLEX has the same frame layout as 4-level (dotting,
            // FIW, Sync 2, then the column-interleaved data block), so run the
            // bits through the symbol path: bit 1 is the top level, bit 0 the
            // bottom one (`sym > 1` gives the bit back).
            let syms: Vec<u8> = self.stream.iter().map(|&b| if b != 0 { 3 } else { 0 }).collect();
            decode_symbols_inner(&syms, self.baud, true)
        } else {
            decode_symbols_inner(&self.stream, self.baud, self.live)
        };
        keep_last(&mut self.stream, 64 + 48 + 80 + demod::data_symbols(self.mode.sym_rate));
        out
    }

    /// Smoothed channel power level in dBFS.
    fn level_dbfs(&self) -> f32 {
        if self.offair_4level {
            return 10.0 * self.level.max(1e-12).log10();
        }
        match (&self.bit_demod, &self.sym_demod) {
            (Some(d), _) => d.level_dbfs(),
            (_, Some(d)) => d.level_dbfs(),
            _ => f32::NEG_INFINITY,
        }
    }
}

/// Lane configuration for a [`FlexChannelDecoder`]: a single fixed-rate lane, or
/// the auto-detect race across all three FLEX rates.
enum LaneMode {
    /// One lane at the explicitly requested baud.
    Fixed(Lane),
    /// One lane per FLEX rate, racing off the same channel IQ until one of them
    /// decodes a frame (the Sync 1 A-code makes the race self-gating: a burst
    /// only ever decodes in the lane whose rate its A-code resolves to). Once a
    /// lane produces frames it is locked and the others are dropped.
    Auto {
        lanes: Vec<Lane>,
        locked: Option<usize>,
    },
}

/// Decodes one FLEX channel out of a wideband capture.
///
/// Mirrors the POCSAG [`xng_mode_pocsag::PocsagChannelDecoder`] contract: owns
/// an internal [`Ddc`] that mixes by `freq_offset_hz` and decimates the capture
/// to [`CHANNEL_RATE`], runs the FSK demod at the configured baud, and emits
/// [`FlexFrame`]s as frames are recovered.
///
/// Two modes:
/// - **Fixed baud** ([`FlexChannelDecoder::new`] with `baud` ∈ {1600, 3200,
///   6400}): one demod at the given rate.
/// - **Auto rate** ([`FlexChannelDecoder::new_auto`], or `new(.., 0)`): all
///   three rates are demodulated in parallel off the *same* channel IQ (the
///   shared [`CHANNEL_RATE`] is an integer-bit multiple of every rate, so one
///   DDC serves all). The FLEX Sync 1 A-code already encodes the on-air rate, so
///   each lane's decode is self-gating — a 4-level 6400 burst never decodes in
///   the 1600 lane. Whichever lane first decodes a real frame is locked for the
///   rest of the session, so a single decoder handles any FLEX rate on air
///   without being told it in advance.
pub struct FlexChannelDecoder {
    ddc: Option<Ddc>,
    mode: LaneMode,
    channel_buf: Vec<Complex<f32>>,
    /// Channel samples taken in so far.
    samples: u64,
    /// Pages reported lately, with `samples` at the time: the overlap between
    /// scans finds the same page again.
    seen: Vec<(u64, String)>,
    assembler: Assembler,
}

/// Frames in a FLEX cycle times cycles: frame positions wrap at this.
const FRAMES_PER_HOUR: u32 = 128 * 15;
/// A held fragment whose next part hasn't come within this many frames
/// (about 7.5 s) is emitted as incomplete.
const FRAGMENT_WAIT_FRAMES: u32 = 4;
/// A temporary address assignment is forgotten this many frames after the
/// frame it named.
const GROUP_WAIT_FRAMES: u32 = 2;
/// How long a reported page is remembered, in channel samples (10 s, over five
/// frames). A page can only be found twice within one frame's overlap.
const SEEN_SAMPLES: u64 = 10 * CHANNEL_RATE as u64;

fn frame_pos(f: &FlexFrame) -> u32 {
    f.cycle as u32 * 128 + f.frame as u32
}

/// Frames from `from` forward to `to`, across the hourly wrap.
fn frames_after(from: u32, to: u32) -> u32 {
    // Positions come from the air: reduce both first so a bad cycle can't
    // underflow the subtraction.
    (to % FRAMES_PER_HOUR + FRAMES_PER_HOUR - from % FRAMES_PER_HOUR) % FRAMES_PER_HOUR
}

/// Joins pages split over frames and expands group messages.
#[derive(Default)]
struct Assembler {
    /// Pages whose later fragments are still to come.
    pending: Vec<FlexFrame>,
    /// Temporary address assignments: (slot, frame position of the group
    /// message, members).
    groups: Vec<(u8, u32, Vec<u32>)>,
}

impl Assembler {
    fn push(&mut self, f: FlexFrame, out: &mut Vec<FlexFrame>) {
        let now = frame_pos(&f);
        self.expire(now, out);
        if let Some(ins) = f.instruction {
            // The group message comes in the named frame, this cycle or the next.
            let target = if ins.frame as u32 >= f.frame as u32 {
                f.cycle as u32 * 128 + ins.frame as u32
            } else {
                (f.cycle as u32 + 1) % 15 * 128 + ins.frame as u32
            };
            match self.groups.iter_mut().find(|g| g.0 == ins.temp && g.1 == target) {
                Some(g) => {
                    if !g.2.contains(&f.capcode) {
                        g.2.push(f.capcode);
                    }
                }
                None => {
                    self.groups.retain(|g| g.0 != ins.temp);
                    self.groups.push((ins.temp, target, vec![f.capcode]));
                }
            }
            return;
        }
        let mut f = f;
        if let Some(slot) = frame::temp_slot(f.capcode) {
            if let Some(g) = self.groups.iter().find(|g| g.0 == slot) {
                f.group = g.2.clone();
            }
        }
        let Some(h) = f.header else {
            out.push(f);
            return;
        };
        let held = self.pending.iter().position(|p| p.capcode == f.capcode);
        if h.fragment == 3 {
            // A new message: anything still held for this pager lost its tail.
            if let Some(i) = held {
                let mut old = self.pending.remove(i);
                old.incomplete = true;
                out.push(old);
            }
            if h.continued {
                self.pending.push(f);
            } else {
                self.finish_group(&f);
                out.push(f);
            }
            return;
        }
        // A continuation fragment: the joined page takes this frame's place.
        let (cycle, frame_no) = (f.cycle, f.frame);
        let mut whole = match held {
            Some(i) => {
                let mut p = self.pending.remove(i);
                p.text.push_str(&f.text);
                p.fragments += 1;
                p.fec_corrected += f.fec_corrected;
                p.raw.extend_from_slice(&f.raw);
                if let Some(ph) = p.header.as_mut() {
                    ph.check_ok &= h.check_ok;
                    ph.continued = h.continued;
                }
                if p.group.is_empty() {
                    p.group = f.group.clone();
                }
                p
            }
            None => {
                f.incomplete = true;
                f
            }
        };
        whole.cycle = cycle;
        whole.frame = frame_no;
        if h.continued {
            self.pending.push(whole);
        } else {
            self.finish_group(&whole);
            out.push(whole);
        }
    }

    fn finish_group(&mut self, f: &FlexFrame) {
        if let Some(slot) = frame::temp_slot(f.capcode) {
            self.groups.retain(|g| g.0 != slot);
        }
    }

    fn expire(&mut self, now: u32, out: &mut Vec<FlexFrame>) {
        let mut i = 0;
        while i < self.pending.len() {
            // Counted from the newest fragment's frame.
            let age = frames_after(frame_pos(&self.pending[i]), now);
            if age > FRAGMENT_WAIT_FRAMES && age < FRAMES_PER_HOUR / 2 {
                let mut p = self.pending.remove(i);
                p.incomplete = true;
                out.push(p);
            } else {
                i += 1;
            }
        }
        self.groups.retain(|g| {
            let late = frames_after(g.1, now);
            !(late > GROUP_WAIT_FRAMES && late < FRAMES_PER_HOUR / 2)
        });
    }

    fn flush(&mut self) -> Vec<FlexFrame> {
        self.groups.clear();
        self.pending
            .drain(..)
            .map(|mut p| {
                p.incomplete = true;
                p
            })
            .collect()
    }
}

impl FlexChannelDecoder {
    /// `input_rate` is any capture rate ≥ [`CHANNEL_RATE`] (a non-integer
    /// multiple is resampled by the DDC). `freq_offset_hz` is the FLEX channel
    /// center relative to the capture center. `baud` is the information bit
    /// rate: **1600** (2-FSK), **3200** (4-FSK, 1600 sym/s, Phases A/B),
    /// **6400** (4-FSK, 3200 sym/s, Phases A/B/C/D), **or `0` to auto-detect the
    /// rate from the Sync 1 A-code** (equivalent to [`new_auto`](Self::new_auto)).
    pub fn new(input_rate: f64, freq_offset_hz: f64, baud: u32) -> Result<Self, String> {
        if baud == 0 {
            return Self::new_auto(input_rate, freq_offset_hz);
        }
        demod::FlexMode::from_baud(baud).ok_or_else(|| {
            format!(
                "unsupported FLEX baud {baud}; use 1600 (2-FSK), 3200 / 6400 (4-FSK), or 0 for auto"
            )
        })?;
        Ok(Self {
            ddc: Self::make_ddc(input_rate, freq_offset_hz)?,
            mode: LaneMode::Fixed(Lane::new(baud)),
            channel_buf: Vec::new(),
            samples: 0,
            seen: Vec::new(),
            assembler: Assembler::default(),
        })
    }

    /// Auto-detect the FLEX rate (1600 / 3200 / 6400 bps) from the on-air
    /// signal. Every rate is demodulated in parallel off the same channel IQ;
    /// the Sync 1 A-code (read at the always-1600 sym/s sync) selects the data
    /// rate, so each lane's `decode_symbols`/`decode_bits` only commits a burst
    /// whose A-code resolves to that lane's rate. The first lane to decode a
    /// frame is locked for the session. Use this when the channel's rate is
    /// unknown — real US paging is commonly 4-level (3200 / 6400 bps), not the
    /// 1600-bps base rate.
    pub fn new_auto(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let lanes = vec![
            Lane::new_auto(1600),
            Lane::new_auto(3200),
            Lane::new_auto(6400),
        ];
        Ok(Self {
            ddc: Self::make_ddc(input_rate, freq_offset_hz)?,
            mode: LaneMode::Auto {
                lanes,
                locked: None,
            },
            channel_buf: Vec::new(),
            samples: 0,
            seen: Vec::new(),
            assembler: Assembler::default(),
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

    /// The information bit rate currently in use: the fixed rate, or the locked
    /// auto-detected rate, or `None` if auto-detect has not yet committed.
    pub fn baud(&self) -> Option<u32> {
        match &self.mode {
            LaneMode::Fixed(lane) => Some(lane.baud),
            LaneMode::Auto {
                lanes,
                locked: Some(i),
            } => Some(lanes[*i].baud),
            LaneMode::Auto { .. } => None,
        }
    }

    /// Feed capture IQ; returns newly completed FLEX frames.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<FlexFrame> {
        // DDC once; every lane shares the same channel IQ (CHANNEL_RATE is an
        // integer-bit multiple of all three rates).
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };

        // Counted from before this chunk, so the last chunk's pages are still
        // known however long this one is.
        let oldest = self.samples.saturating_sub(SEEN_SAMPLES);
        self.seen.retain(|(at, _)| *at >= oldest);
        self.samples += channel.len() as u64;

        let decoded = match &mut self.mode {
            LaneMode::Fixed(lane) => {
                lane.feed(channel);
                lane.decode_new()
            }
            LaneMode::Auto { lanes, locked } => {
                if let Some(i) = locked {
                    let lane = &mut lanes[*i];
                    lane.feed(channel);
                    lane.decode_new()
                } else {
                    // Race: feed every lane, decode each, and lock the first lane
                    // that produces a frame. The A-code gate inside each lane's
                    // decode means only the true-rate lane can ever decode, so
                    // the lock is correct as soon as any frame appears.
                    let mut decoded = Vec::new();
                    let mut winner = None;
                    for (i, lane) in lanes.iter_mut().enumerate() {
                        lane.feed(channel);
                        let frames = lane.decode_new();
                        if !frames.is_empty() && winner.is_none() {
                            winner = Some(i);
                            decoded = frames;
                        }
                    }
                    if let Some(i) = winner {
                        *locked = Some(i);
                        // The other lanes are never fed again.
                        for (j, lane) in lanes.iter_mut().enumerate() {
                            if j != i {
                                lane.stream = Vec::new();
                                lane.iq = Vec::new();
                            }
                        }
                    }
                    decoded
                }
            }
        };

        let mut out = Vec::new();
        for f in decoded {
            let key = format!(
                "{}|{}|{}|{}|{}|{}",
                f.capcode,
                f.cycle,
                f.frame,
                f.kind.as_str(),
                f.long_address,
                f.text
            );
            if !self.seen.iter().any(|(_, k)| *k == key) {
                self.seen.push((self.samples, key));
                self.assembler.push(f, &mut out);
            }
        }
        out
    }

    /// Pages still waiting for a fragment at the end of the input, marked
    /// incomplete.
    pub fn flush(&mut self) -> Vec<FlexFrame> {
        self.assembler.flush()
    }

    /// Smoothed channel power level in dBFS. During auto-detect (before lock)
    /// this reflects the first lane's estimate; once a rate is fixed or locked
    /// it is that lane's level.
    pub fn level_dbfs(&self) -> f32 {
        match &self.mode {
            LaneMode::Fixed(lane) => lane.level_dbfs(),
            LaneMode::Auto {
                lanes,
                locked: Some(i),
            } => lanes[*i].level_dbfs(),
            LaneMode::Auto { lanes, .. } => lanes
                .first()
                .map(|l| l.level_dbfs())
                .unwrap_or(f32::NEG_INFINITY),
        }
    }
}

/// Convert a decoded FLEX frame into the normalized bus message.
///
/// `kind` is the message class (`alpha` / `numeric` / `tone`); `details` is a
/// JSON object with `capcode`, `long_address`, `frame`, `cycle`, `baud`, and
/// `text`. `decode.crc_ok` is true (every emitted word passed BCH+parity,
/// possibly after correction); `fec_corrected` carries the total bits flipped.
pub fn to_message(
    f: &FlexFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    let mut details = serde_json::json!({
        "capcode": f.capcode,
        "long_address": f.long_address,
        "frame": f.frame,
        "cycle": f.cycle,
        "baud": f.baud,
        "text": f.text,
    });
    if let Some(h) = f.header {
        details["message_number"] = h.number.into();
    }
    if f.fragments > 1 {
        details["fragments"] = f.fragments.into();
    }
    if f.incomplete {
        details["incomplete"] = true.into();
    }
    if let Some(slot) = frame::temp_slot(f.capcode) {
        details["temp_address"] = slot.into();
        details["group"] = f.group.clone().into();
    }
    Message {
        mode: Mode::Flex,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: f.header.is_none_or(|h| h.check_ok) && !f.incomplete,
            fec_corrected: Some(f.fec_corrected),
            errors: None,
        },
        body: MessageBody::Flex {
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
    fn frames_after_survives_out_of_range_positions() {
        // A cycle of 15 from a corrupt FIW puts the position past the hour.
        let bad = 15 * 128 + 127;
        assert!(frames_after(bad, 0) < FRAMES_PER_HOUR);
        assert!(frames_after(0, bad) < FRAMES_PER_HOUR);
        assert_eq!(frames_after(1910, 5), 15);
    }

    /// Pack a FLEX alpha word: char0 (bits 0..=6), char1 (7..=13), char2 (14..=20).
    fn alpha_word(c0: u8, c1: u8, c2: u8) -> u32 {
        ((c0 & 0x7F) as u32) | (((c1 & 0x7F) as u32) << 7) | (((c2 & 0x7F) as u32) << 14)
    }

    /// Build a documented FLEX alpha message body: a header word, a signature word
    /// (low-7 = signature byte, upper 14 = first two text chars), then content
    /// words (3 chars each). `sig_byte` is the non-display signature/checksum.
    fn alpha_body(header_frag: u32, sig_byte: u8, text: &str) -> Vec<u32> {
        let bytes = text.as_bytes();
        // Header word: fragment number in bits 11..=12 (rest zero is fine here).
        let header = (header_frag & 0x3) << 11;
        // Signature word carries the first two text chars in its upper 14 bits.
        let c0 = *bytes.first().unwrap_or(&0x03);
        let c1 = *bytes.get(1).unwrap_or(&0x03);
        let sig = ((sig_byte & 0x7F) as u32) | (((c0 & 0x7F) as u32) << 7) | (((c1 & 0x7F) as u32) << 14);
        let mut body = vec![header, sig];
        // Remaining chars, 3 per content word, ETX-terminated then padded.
        let mut rest: Vec<u8> = bytes[bytes.len().min(2)..].to_vec();
        rest.push(0x03); // ETX terminator
        while !rest.len().is_multiple_of(3) {
            rest.push(0x03);
        }
        for ch in rest.chunks(3) {
            body.push(alpha_word(ch[0], ch[1], ch[2]));
        }
        body
    }

    /// The off-air alpha decoder drops the leading message HEADER word and the
    /// signature byte, so text begins at the first REAL character — never at the
    /// spurious signature/header symbol the live decoder used to emit.
    #[test]
    fn alpha_offair_strips_header_and_signature() {
        // Vector points at the HEADER word; signature word follows.
        let body = alpha_body(3, b'!', "KEN NAG 2");
        assert_eq!(decode_alpha_offair(&body), "KEN NAG 2");

        // Vector points DIRECTLY at the signature word (no separate header word):
        // its two upper chars are real text, so only the signature byte is dropped.
        let sig = alpha_word(b'%', b'1', b'1'); // sig byte '%', chars "11"
        let mut direct = vec![sig];
        for ch in [alpha_word(b':', b'5', b'0'), alpha_word(0x03, 0x03, 0x03)] {
            direct.push(ch);
        }
        assert_eq!(decode_alpha_offair(&direct), "11:50");
    }

    /// The body terminates at the first ETX (0x03): an over-long VIW length that
    /// runs into the next message's words must NOT bleed that text in.
    #[test]
    fn alpha_offair_terminates_at_etx_no_bleed() {
        let mut body = alpha_body(3, b'#', "HELLO"); // ends with ETX after "HELLO"
        // Append junk "words" from a following message — must be ignored.
        body.push(alpha_word(b'X', b'Y', b'Z'));
        body.push(alpha_word(b'Q', b'Q', b'Q'));
        assert_eq!(decode_alpha_offair(&body), "HELLO");
    }

    /// The synthetic [`frame::decode_alpha`] (no header) and the off-air decoder
    /// (header + signature) must NOT be confused: synthetic text begins at word 0
    /// char 0, so applying header stripping to it would lose characters. This
    /// guards the routing (live lanes → offair; fixed/synthetic lanes → plain).
    #[test]
    fn synthetic_alpha_keeps_first_char() {
        let words = [alpha_word(b'H', b'I', b'!')];
        assert_eq!(frame::decode_alpha(&words), "HI!");
    }

    /// The live garble gate drops random-ASCII bodies (no word structure / heavy
    /// odd punctuation) but keeps real human text — including no-space tokens
    /// (URLs/IDs) that score zero junk.
    #[test]
    fn alpha_garble_gate_separates_text_from_noise() {
        // Real multi-word message: kept.
        assert!(!alpha_is_garble("KEN NAG 2 #160754 [AZ6/3811]"));
        assert!(!alpha_is_garble("Subj:Logistics Technician Escalation"));
        // Real no-space token (zero junk): kept.
        assert!(!alpha_is_garble("https://example.com/path?id=12345"));
        // Fully-garbled random ASCII: dropped (heavy odd punctuation + no spaces).
        assert!(alpha_is_garble("VH=P@3jE6lbAZMhFKVba[4>^>Hnnm99UkHFS`cHm"));
        assert!(alpha_is_garble("[j:LiG>7?^MbLRS`AU=4T>KZdO:PcC[m\\MBmbT"));
        // Live off-air junk that slipped the old gate — caught now:
        // random mixed-case with ≤1 odd symbol (under the junk floor)…
        assert!(alpha_is_garble("gMgUDJLa[7FRJc>m81JL92"));
        assert!(alpha_is_garble("V?Fi8OdkYC[9fg1ZoWnDa3"));
        // …pure-hex `u…v`-wrapped pages (zero junk symbols — run-density tell)…
        assert!(alpha_is_garble("uC000F7038F08015D5C64v"));
        assert!(alpha_is_garble("u8000F7016EB6v"));
        assert!(alpha_is_garble("u82011B650800B4D1ADv^PW"));
        // …and one carrying a raw control char.
        assert!(alpha_is_garble("u82011B640800B414A0v\u{05}3"));
        // Real no-space tokens still kept (long same-class runs / short).
        assert!(!alpha_is_garble("+18888581081"));
        assert!(!alpha_is_garble("704091222"));
        assert!(!alpha_is_garble("https://example.com/path?id=12345"));
    }

    #[test]
    fn channel_rate_is_integer_bit_multiple() {
        for &baud in &demod::BAUDS {
            let spb = CHANNEL_RATE / baud;
            assert_eq!(
                spb.fract(),
                0.0,
                "{baud} Bd → {spb} samples/bit not integer"
            );
        }
        assert!(CHANNEL_RATE >= 2.0 * CHANNEL_PASSBAND_HZ);
    }

    /// Hand-build a complete FLEX frame from the SPEC-cited field layout and
    /// assert the decoder recovers capcode / frame / cycle / page-type / text.
    ///
    /// Layout (multimon-ng `demod_flex.c`):
    ///   - FIW: cycle bits 4..=7, frame bits 8..=14, checksum nibbles sum mod16=F.
    ///   - phase word 0 = BIW: address offset = (bits8..9)+1, vector offset bits10..15.
    ///   - address word: capcode = aw1 - 0x8000.
    ///   - VIW: type bits 4..=6 (5=alphanumeric); message start bits 7..=13,
    ///     length bits 14..=20.
    ///   - alphanumeric body: 7-bit chars LSB-first, 3 per 21-bit word.
    ///
    /// Every 32-bit word is BCH(31,21)+parity encoded via [`bch::encode`].
    fn build_alpha_frame(capcode: u32, cycle: u32, frame_no: u32, text: &str) -> Vec<u32> {
        // ---- FIW ----
        let body = (cycle << 4) | (frame_no << 8);
        let partial = ((body >> 4) & 0xF)
            + ((body >> 8) & 0xF)
            + ((body >> 12) & 0xF)
            + ((body >> 16) & 0xF)
            + ((body >> 20) & 0x1);
        let c = (0xFu32.wrapping_sub(partial)) & 0xF;
        let fiw = bch::encode(body | c);

        // ---- phase words ----
        let mut phase = vec![0u32; frame::WORDS_PER_PHASE];
        // Layout choice: address field starts at word 1 (aoffset=1 -> bits8..9=0),
        // vector field starts at word 2 (voffset=2), message starts at word 3.
        let aoffset_field = 0u32; // (0)+1 = 1
        let voffset = 2u32;
        let biw_data = (aoffset_field << 8) | (voffset << 10);
        phase[0] = bch::encode(biw_data);

        // Address word at index 1: capcode = aw1 - 0x8000 -> aw1 = capcode+0x8000.
        let aw1 = (capcode + 0x8000) & 0x1F_FFFF;
        phase[1] = bch::encode(aw1);

        // Message body words: 7-bit chars, 3 per word, starting at word 3.
        let msg_start = 3u32;
        let bytes = text.as_bytes();
        let nwords = bytes.len().div_ceil(3);
        let mut mwords = Vec::new();
        for wi in 0..nwords {
            let mut data = 0u32;
            for slot in 0..3 {
                let bi = wi * 3 + slot;
                if bi < bytes.len() {
                    data |= ((bytes[bi] as u32) & 0x7F) << (slot * 7);
                }
            }
            mwords.push(bch::encode(data));
        }
        for (k, &mw) in mwords.iter().enumerate() {
            phase[msg_start as usize + k] = mw;
        }

        // VIW at index 2: type=5 (alpha), msg start bits7..13, length bits14..20.
        let viw_data = (5u32 << 4) | (msg_start << 7) | ((nwords as u32) << 14);
        phase[2] = bch::encode(viw_data);

        // Fill remaining phase words with valid (all-zero-data) words so BCH
        // passes and they classify benignly.
        for w in phase.iter_mut() {
            if *w == 0 {
                *w = bch::encode(0);
            }
        }

        let mut words = vec![fiw];
        words.extend(phase);
        words
    }

    #[test]
    fn decode_bits_recovers_spec_alpha_page() {
        let capcode = 1_234_567u32;
        let cycle = 7u32;
        let frame_no = 33u32;
        let words = build_alpha_frame(capcode, cycle, frame_no, "HELLO WORLD");
        let bits = modulate::frame_bits(64, &words);

        let frames = decode_bits(&bits, 1600);
        let f = frames
            .iter()
            .find(|f| f.capcode == capcode)
            .unwrap_or_else(|| panic!("expected capcode {capcode}; got {frames:?}"));
        assert_eq!(f.kind, FlexKind::Alpha);
        assert_eq!(f.cycle, 7);
        assert_eq!(f.frame, 33);
        assert_eq!(f.page_type, PageType::Alphanumeric);
        assert!(f.text.starts_with("HELLO WORLD"), "got {:?}", f.text);
    }

    /// `new(.., 0)` is the documented alias for `new_auto`: it routes to the
    /// auto path (no committed baud until a signal locks one).
    #[test]
    fn new_with_zero_baud_selects_auto() {
        let dec = FlexChannelDecoder::new(CHANNEL_RATE, 0.0, 0).unwrap();
        assert_eq!(
            dec.baud(),
            None,
            "baud 0 must select auto (no fixed rate yet)"
        );
        let dec_auto = FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0).unwrap();
        assert_eq!(dec_auto.baud(), None);
        // Fixed constructors report their rate immediately.
        assert_eq!(
            FlexChannelDecoder::new(CHANNEL_RATE, 0.0, 6400)
                .unwrap()
                .baud(),
            Some(6400)
        );
        // Unsupported baud is rejected.
        assert!(FlexChannelDecoder::new(CHANNEL_RATE, 0.0, 2400).is_err());
    }

    /// A-code GATE: a Sync 1 whose A-code is a 4-level mode (here the 6400-bps
    /// `0xDEA0`) must NOT decode in the 1600-bps 2-level path — otherwise the
    /// 4-level data (whose Sync 1 is still 2-level @1600) would be mis-read as
    /// 1600. This is what makes the auto-detect lanes self-gating on the A-code.
    #[test]
    fn decode_bits_rejects_non_1600_a_code() {
        let words = build_alpha_frame(1_234_567, 7, 33, "HELLO WORLD");
        // Build a Sync 1 with the 6400-bps 4-level A-code (0xDEA0) before the
        // marker: preamble | A | marker | ~A | data.
        let a = demod::A_CODE_3200_4;
        let mut bits = Vec::new();
        for i in 0..64 {
            bits.push((i % 2 == 0) as u8);
        }
        for i in (0..16).rev() {
            bits.push(((a >> i) & 1) as u8); // A-code, MSB-first
        }
        for i in (0..32).rev() {
            bits.push(((frame::SYNC_MARKER_B >> i) & 1) as u8); // marker
        }
        for i in (0..16).rev() {
            bits.push((((!a) >> i) & 1) as u8); // ~A field
        }
        for &w in &words {
            modulate::push_word_lsb(&mut bits, w);
        }
        // The 1600 path must reject this (wrong A-code) → no frames.
        let frames = decode_bits(&bits, 1600);
        assert!(
            frames.is_empty(),
            "1600 path must reject a 4-level A-code Sync 1; got {frames:?}"
        );
        // But a genuine 1600 A-code (via frame_bits) decodes fine.
        let ok = modulate::frame_bits(64, &build_alpha_frame(1_234_567, 7, 33, "HELLO WORLD"));
        assert!(decode_bits(&ok, 1600)
            .iter()
            .any(|f| f.capcode == 1_234_567));
    }

    /// Auto-detect must NOT false-lock on pure noise (no valid Sync 1 / A-code
    /// anywhere) — baud stays unset and no frames are emitted.
    #[test]
    fn auto_does_not_lock_on_noise() {
        let mut dec = FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0).unwrap();
        // Deterministic pseudo-random complex noise.
        let mut lfsr = 0x1357_9BDFu32;
        let noise: Vec<Complex<f32>> = (0..200_000)
            .map(|_| {
                lfsr ^= lfsr << 13;
                lfsr ^= lfsr >> 17;
                lfsr ^= lfsr << 5;
                let re = (lfsr & 0xFFFF) as f32 / 32768.0 - 1.0;
                lfsr ^= lfsr << 7;
                let im = (lfsr & 0xFFFF) as f32 / 32768.0 - 1.0;
                Complex::new(re, im)
            })
            .collect();
        let frames = dec.process(&noise);
        assert!(frames.is_empty(), "auto false-locked on noise: {frames:?}");
        assert_eq!(dec.baud(), None, "auto committed a baud on pure noise");
    }

    /// Spec-constructed numeric page: digits via the FLEX 4-bit table.
    #[test]
    fn decode_bits_recovers_spec_numeric_page() {
        let capcode = 555_000u32;
        // FIW cycle=1, frame=2.
        let body = (1u32 << 4) | (2u32 << 8);
        let partial = ((body >> 4) & 0xF)
            + ((body >> 8) & 0xF)
            + ((body >> 12) & 0xF)
            + ((body >> 16) & 0xF)
            + ((body >> 20) & 0x1);
        let c = (0xFu32.wrapping_sub(partial)) & 0xF;
        let fiw = bch::encode(body | c);

        let mut phase = vec![0u32; frame::WORDS_PER_PHASE];
        let voffset = 2u32;
        phase[0] = bch::encode(voffset << 10); // aoffset=1 (field 0)
        phase[1] = bch::encode((capcode + 0x8000) & 0x1F_FFFF);

        // Numeric body "12345" -> 4-bit groups LSB-first, one word at index 3.
        let digits = [1u32, 2, 3, 4, 5];
        let mut data = 0u32;
        for (k, &d) in digits.iter().enumerate() {
            data |= d << (k * 4);
        }
        phase[3] = bch::encode(data);

        // VIW type=3 (standard numeric), start word 3, length 1.
        phase[2] = bch::encode((3u32 << 4) | (3u32 << 7) | (1u32 << 14));

        for w in phase.iter_mut() {
            if *w == 0 {
                *w = bch::encode(0);
            }
        }

        let mut words = vec![fiw];
        words.extend(phase);
        let bits = modulate::frame_bits(64, &words);
        let frames = decode_bits(&bits, 1600);
        let f = frames
            .iter()
            .find(|f| f.capcode == capcode)
            .expect("numeric page");
        assert_eq!(f.kind, FlexKind::Numeric);
        assert!(f.text.starts_with("12345"), "got {:?}", f.text);
    }

    /// Spec-constructed tone-only page: VIW type=2 (tone), no message body.
    #[test]
    fn decode_bits_recovers_spec_tone_page() {
        let capcode = 99_999u32;
        let body = (3u32 << 4) | (10u32 << 8);
        let partial = ((body >> 4) & 0xF)
            + ((body >> 8) & 0xF)
            + ((body >> 12) & 0xF)
            + ((body >> 16) & 0xF)
            + ((body >> 20) & 0x1);
        let c = (0xFu32.wrapping_sub(partial)) & 0xF;
        let fiw = bch::encode(body | c);

        let mut phase = vec![0u32; frame::WORDS_PER_PHASE];
        phase[0] = bch::encode(2u32 << 10); // aoffset=1, voffset=2
        phase[1] = bch::encode((capcode + 0x8000) & 0x1F_FFFF);
        phase[2] = bch::encode(2u32 << 4); // VIW type=2 tone
        for w in phase.iter_mut() {
            if *w == 0 {
                *w = bch::encode(0);
            }
        }
        let mut words = vec![fiw];
        words.extend(phase);
        let bits = modulate::frame_bits(64, &words);
        let frames = decode_bits(&bits, 1600);
        let f = frames
            .iter()
            .find(|f| f.capcode == capcode)
            .expect("tone page");
        assert_eq!(f.kind, FlexKind::Tone);
        assert_eq!(f.page_type, PageType::Tone);
        assert!(f.text.is_empty());
    }

    #[test]
    fn to_message_emits_flex_body() {
        let f = FlexFrame {
            capcode: 1_000_000,
            long_address: false,
            cycle: 3,
            frame: 64,
            baud: 1600,
            kind: FlexKind::Alpha,
            page_type: PageType::Alphanumeric,
            text: "TEST".into(),
            fec_corrected: 2,
            raw: vec![0xDE, 0xAD],
            header: None,
            fragments: 1,
            incomplete: false,
            group: Vec::new(),
            instruction: None,
        };
        let source = Provenance {
            station: xng_types::StationIdentity::new("XX-TEST-FLEX"),
            app: xng_types::AppInfo::xng(),
            sdr: None,
            channel: None,
        };
        let msg = to_message(&f, 929_000_000, -28.0, source);
        assert_eq!(msg.mode, Mode::Flex);
        match &msg.body {
            MessageBody::Flex { kind, details } => {
                assert_eq!(kind, "alpha");
                assert_eq!(details["capcode"], 1_000_000);
                assert_eq!(details["frame"], 64);
                assert_eq!(details["cycle"], 3);
                assert_eq!(details["baud"], 1600);
                assert_eq!(details["text"], "TEST");
                assert_eq!(details["long_address"], false);
            }
            other => panic!("expected Flex body, got {other:?}"),
        }
        assert!(msg.decode.crc_ok);
        assert_eq!(msg.decode.fec_corrected, Some(2));
    }

    /// SYNTHETIC DEMOD VALIDATION (reported as synthetic): modulate a real
    /// spec-built alpha frame to 2-FSK IQ, add complex AWGN, demod through the
    /// full channel decoder, and require the spec page to be recovered intact.
    #[test]
    fn demod_recovers_page_synth_iq() {
        let baud = 1600u32;
        let capcode = 1_234_567u32;
        let words = build_alpha_frame(capcode, 7, 33, "PAGE ME");
        // Long dotting preamble so the demod's DC/timing loops settle.
        let bits = modulate::frame_bits(600, &words);
        let iq = modulate::modulate_iq(&bits, CHANNEL_RATE, baud as f64, 1200.0, 1.0);
        let snr_db = 16.0;
        let noisy = modulate::add_awgn(&iq, snr_db, 0xC0FFEE);

        let mut dec = FlexChannelDecoder::new(CHANNEL_RATE, 1200.0, baud).unwrap();
        let frames = dec.process(&noisy);
        assert!(
            frames.iter().any(|f| f.capcode == capcode
                && f.kind == FlexKind::Alpha
                && f.text.starts_with("PAGE ME")),
            "synthetic AWGN demod @ {snr_db} dB SNR failed to recover the page; got {frames:?}"
        );
    }

    /// SYNTHETIC raw-BER measurement (reported as synthetic) at 1600 Bd 2-FSK.
    /// Modulate a known pseudo-random NRZ pattern, add AWGN, demod, align on the
    /// Sync 1 marker, and count bit errors over the data region. Asserts the raw
    /// (pre-FEC) BER is low enough at a moderate SNR that BCH(31,21,2) can clean
    /// up the residual. No real-RF IQ exists, so this is purely synthetic.
    #[test]
    fn demod_raw_ber_synth_iq() {
        let baud = demod::BAUD_1600;
        // Deterministic pseudo-random payload of valid FLEX words.
        let mut words = Vec::new();
        let mut lfsr = 0xACE1u32;
        for _ in 0..frame::WORDS_PER_PHASE {
            let mut data = 0u32;
            for _ in 0..21 {
                let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 15);
                data = (data << 1) | bit;
            }
            words.push(bch::encode(data & 0x1F_FFFF));
        }
        let tx_bits = modulate::frame_bits(600, &words);
        let iq = modulate::modulate_iq(&tx_bits, CHANNEL_RATE, baud, 600.0, 1.0);
        let snr_db = 14.0;
        let noisy = modulate::add_awgn(&iq, snr_db, 0x1234_5678);

        let mut d = demod::FskDemod::new(baud);
        let mut rx = Vec::new();
        d.process(&noisy, &mut rx);
        let (sync_off, inverted) =
            demod::find_sync(&rx, SYNC_MAX_ERR).expect("sync must lock in BER test");
        // Data region begins after the 32-bit marker in both tx and rx. In tx
        // the marker follows preamble(600) + the 16-bit A-code, so it ends at
        // 600 + 16 + 32.
        let data_start_rx = sync_off + 32;
        let data_start_tx = 600 + 16 + 32;

        let mut errors = 0usize;
        let mut total = 0usize;
        for (k, &t) in tx_bits[data_start_tx..].iter().enumerate() {
            let ri = data_start_rx + k;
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
        assert!(total > 1000, "too few bits compared ({total})");
        assert!(
            ber < 0.05,
            "1600 Bd @ {snr_db} dB: raw BER {ber:.4} too high ({errors}/{total})"
        );
    }

    // ---------------------------------------------------------------------
    // 4-level FSK (3200 / 6400 bps) tests
    // ---------------------------------------------------------------------

    /// INDEPENDENT spec re-derivation of the FLEX column interleave, used only by
    /// the 4-FSK ground-truth decode test so that test does NOT rely on
    /// [`modulate::interleave_phases`] (which is the literal inverse of the
    /// de-interleaver — using it would be a self-consistency loopback).
    ///
    /// Directly from multimon-ng `read_data`: symbol counter `c` addresses word
    /// `idx = ((c>>5)&0xFFF8)|(c&7)`; bits shift in MSB-first so the k-th bit
    /// into a word lands at bit position k, where for the k-th visit within an
    /// 8-word block the pass index is `(c mod 256)/8`. bit_a→PhaseA(/C),
    /// bit_b→PhaseB(/D); at 3200 sym/s consecutive symbols alternate A/B vs C/D.
    fn interleave_phases_spec(mode: demod::FlexMode, phases: &[Vec<u32>]) -> Vec<u8> {
        let n = demod::data_symbols(mode.sym_rate);
        let four = mode.levels == 4;
        let two_phase = mode.sym_rate == 3200;
        // multimon-ng table inverse: (bit_a,bit_b) -> symbol.
        let dibit_sym = |a: u8, b: u8| match (a & 1, b & 1) {
            (0, 0) => 0u8,
            (0, 1) => 1,
            (1, 1) => 2,
            (1, 0) => 3,
            _ => unreachable!(),
        };
        let bit = |p: &Vec<u32>, idx: usize, pos: usize| ((p[idx] >> pos) & 1) as u8;

        let mut out = Vec::with_capacity(n);
        let mut counter: u32 = 0;
        let mut toggle = 0u8;
        while out.len() < n {
            let idx = (((counter >> 5) & 0xFFF8) | (counter & 7)) as usize;
            let pos = ((counter % 256) / 8) as usize;
            let (pa, pb) = if two_phase && toggle == 1 {
                (2, 3)
            } else {
                (0, 1)
            };
            let a = bit(&phases[pa], idx, pos);
            let b = if four { bit(&phases[pb], idx, pos) } else { 0 };
            out.push(dibit_sym(a, b));
            if two_phase {
                if toggle == 1 {
                    counter += 1;
                    toggle = 0;
                } else {
                    toggle = 1;
                }
            } else {
                counter += 1;
            }
        }
        out
    }

    /// Build the full 4-level symbol frame (Sync1 A-code + FIW + Sync2 + DATA)
    /// using the INDEPENDENT spec interleave above, NOT the modulator helper.
    fn build_symbol_frame_spec(
        mode: demod::FlexMode,
        a_code: u16,
        fiw_word: u32,
        phases: &[Vec<u32>],
        dotting: usize,
    ) -> Vec<u8> {
        // Sync bits are read as `(sym<2)`: bit "1" -> low tone (sym 0).
        let sync_sym = |b: u8| if b != 0 { 0u8 } else { 3u8 };
        // FIW bits are read as `(sym>1)` (bit_a): bit "1" -> high tone (sym 3).
        let fiw_sym = |b: u8| if b != 0 { 3u8 } else { 0u8 };
        let mut s = Vec::new();
        for i in 0..dotting {
            s.push(if i % 2 == 0 { 3 } else { 0 });
        }
        let sync64: u64 = ((a_code as u64) << 48)
            | ((frame::SYNC_MARKER_B as u64) << 16)
            | ((!a_code) as u64 & 0xFFFF);
        for i in (0..64).rev() {
            s.push(sync_sym(((sync64 >> i) & 1) as u8));
        }
        for i in 0..16 {
            s.push(if i % 2 == 0 { 3 } else { 0 });
        }
        // FIW: emit bit 0 first (LSB-first), 32 symbols.
        for i in 0..32 {
            s.push(fiw_sym(((fiw_word >> i) & 1) as u8));
        }
        let sync2 = (mode.sym_rate as usize) * 25 / 1000;
        for i in 0..sync2 {
            s.push(if i % 2 == 0 { 3 } else { 0 });
        }
        s.extend(interleave_phases_spec(mode, phases));
        s
    }

    /// SPEC-CITED DECODE (3200 bps, 4-FSK, Phases A/B): hand-build a real FLEX
    /// alpha page in Phase A from the cited field layout, place it in a symbol
    /// frame via the INDEPENDENT spec interleave, and assert `decode_symbols`
    /// recovers the exact capcode / cycle / frame / page-type / text. This
    /// validates the symbol→dibit map, the de-interleave geometry, the FIW
    /// read, and the shared word/page core — against spec, not against the demod.
    #[test]
    fn decode_symbols_recovers_spec_alpha_page_3200() {
        let capcode = 1_234_567u32;
        let cycle = 7u32;
        let frame_no = 33u32;
        let words = build_alpha_frame(capcode, cycle, frame_no, "HELLO WORLD");
        let fiw_word = words[0];
        let phase_a: Vec<u32> = words[1..].to_vec();
        assert_eq!(phase_a.len(), frame::WORDS_PER_PHASE);
        let phase_b = vec![0u32; frame::WORDS_PER_PHASE]; // idle phase

        let mode = demod::FlexMode::from_baud(3200).unwrap();
        let syms = build_symbol_frame_spec(
            mode,
            demod::A_CODE_1600_4,
            fiw_word,
            &[phase_a, phase_b],
            64,
        );

        let frames = decode_symbols(&syms, 3200);
        let f = frames
            .iter()
            .find(|f| f.capcode == capcode)
            .unwrap_or_else(|| panic!("expected capcode {capcode}; got {frames:?}"));
        assert_eq!(f.kind, FlexKind::Alpha);
        assert_eq!(f.cycle, 7);
        assert_eq!(f.frame, 33);
        assert_eq!(f.baud, 3200);
        assert_eq!(f.page_type, PageType::Alphanumeric);
        assert!(f.text.starts_with("HELLO WORLD"), "got {:?}", f.text);
    }

    /// SPEC-CITED DECODE (6400 bps, 4-FSK, Phases A/B/C/D): a numeric page in
    /// Phase A and an alpha page in Phase C — proving the 3200-sym/s phase
    /// alternation (A/B even symbols, C/D odd symbols) de-interleaves correctly.
    #[test]
    fn decode_symbols_recovers_spec_pages_6400_four_phase() {
        // Phase A: numeric "12345".
        let cap_a = 555_000u32;
        let num_words = build_numeric_frame(cap_a, 1, 2, &[1, 2, 3, 4, 5]);
        let fiw_word = num_words[0];
        let phase_a: Vec<u32> = num_words[1..].to_vec();
        let phase_b = vec![0u32; frame::WORDS_PER_PHASE];
        // Phase C: alpha "HI".
        let cap_c = 222_333u32;
        let alpha_words = build_alpha_frame(cap_c, 1, 2, "HI");
        let phase_c: Vec<u32> = alpha_words[1..].to_vec();
        let phase_d = vec![0u32; frame::WORDS_PER_PHASE];

        let mode = demod::FlexMode::from_baud(6400).unwrap();
        let syms = build_symbol_frame_spec(
            mode,
            demod::A_CODE_3200_4,
            fiw_word,
            &[phase_a, phase_b, phase_c, phase_d],
            64,
        );

        let frames = decode_symbols(&syms, 6400);
        let fa = frames
            .iter()
            .find(|f| f.capcode == cap_a)
            .unwrap_or_else(|| panic!("Phase A numeric page missing; got {frames:?}"));
        assert_eq!(fa.kind, FlexKind::Numeric);
        assert!(fa.text.starts_with("12345"), "got {:?}", fa.text);
        let fc = frames
            .iter()
            .find(|f| f.capcode == cap_c)
            .unwrap_or_else(|| panic!("Phase C alpha page missing; got {frames:?}"));
        assert_eq!(fc.kind, FlexKind::Alpha);
        assert!(fc.text.starts_with("HI"), "got {:?}", fc.text);
        assert_eq!(fc.baud, 6400);
    }

    /// Helper: build FIW + 88-word phase for a numeric page (spec layout).
    fn build_numeric_frame(capcode: u32, cycle: u32, frame_no: u32, digits: &[u32]) -> Vec<u32> {
        let body = (cycle << 4) | (frame_no << 8);
        let partial = ((body >> 4) & 0xF)
            + ((body >> 8) & 0xF)
            + ((body >> 12) & 0xF)
            + ((body >> 16) & 0xF)
            + ((body >> 20) & 0x1);
        let c = (0xFu32.wrapping_sub(partial)) & 0xF;
        let fiw = bch::encode(body | c);

        let mut phase = vec![0u32; frame::WORDS_PER_PHASE];
        let voffset = 2u32;
        phase[0] = bch::encode(voffset << 10); // aoffset=1 (field 0)
        phase[1] = bch::encode((capcode + 0x8000) & 0x1F_FFFF);
        // Numeric body at word 3: 4-bit groups LSB-first.
        let mut data = 0u32;
        for (k, &d) in digits.iter().enumerate() {
            data |= (d & 0xF) << (k * 4);
        }
        phase[3] = bch::encode(data);
        // VIW type=3 (standard numeric), start word 3, length 1.
        phase[2] = bch::encode((3u32 << 4) | (3u32 << 7) | (1u32 << 14));
        for w in phase.iter_mut() {
            if *w == 0 {
                *w = bch::encode(0);
            }
        }
        let mut words = vec![fiw];
        words.extend(phase);
        words
    }

    /// The modulator's `interleave_phases` must be the EXACT inverse of
    /// `deinterleave_phases` for every 4-level mode (structural round trip; this
    /// is what licenses the modulator-driven BER test below to use it). Uses
    /// random-ish phase contents so it is not a trivial all-zero pass.
    #[test]
    fn interleave_roundtrips_deinterleave() {
        for baud in [3200u32, 6400] {
            let mode = demod::FlexMode::from_baud(baud).unwrap();
            let n = mode.num_phases();
            let mut phases = Vec::new();
            let mut lfsr = 0xBEEFu32;
            for p in 0..n {
                let mut ph = vec![0u32; frame::WORDS_PER_PHASE];
                for w in ph.iter_mut() {
                    let mut v = 0u32;
                    for _ in 0..32 {
                        let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                        lfsr = (lfsr >> 1) | (bit << 15);
                        v = (v << 1) | bit;
                    }
                    *w = v;
                }
                let _ = p;
                phases.push(ph);
            }
            let syms = modulate::interleave_phases(mode, &phases);
            assert_eq!(syms.len(), demod::data_symbols(mode.sym_rate));
            let back = demod::deinterleave_phases(&syms, mode, false);
            assert_eq!(back.len(), n, "baud {baud} phase count");
            for (p, (orig, got)) in phases.iter().zip(back.iter()).enumerate() {
                assert_eq!(
                    orig, got,
                    "baud {baud} phase {p} not recovered by round trip"
                );
            }
        }
    }

    /// SYNTHETIC DEMOD VALIDATION at 3200 bps (4-FSK): modulate a real
    /// spec-built alpha frame to 4-level FSK IQ, add complex AWGN, demod through
    /// the full channel decoder, and require the page to be recovered intact.
    /// Reported as synthetic; no off-air 4-FSK FLEX IQ is available.
    #[test]
    fn demod_recovers_page_4fsk_3200_synth_iq() {
        let baud = 3200u32;
        let mode = demod::FlexMode::from_baud(baud).unwrap();
        let capcode = 1_234_567u32;
        let words = build_alpha_frame(capcode, 7, 33, "PAGE ME");
        let fiw_word = words[0];
        let phase_a: Vec<u32> = words[1..].to_vec();
        let phase_b = vec![0u32; frame::WORDS_PER_PHASE];
        let syms = modulate::frame_symbols(
            600,
            mode,
            demod::A_CODE_1600_4,
            fiw_word,
            mode.sym_rate as usize * 25 / 1000,
            &[phase_a, phase_b],
        );
        let iq =
            modulate::modulate_symbols_iq(&syms, CHANNEL_RATE, mode.sym_rate as f64, 1200.0, 1.0);
        // 4-level FSK needs ~6 dB more SNR than 2-level for the same BER (the
        // inner tones halve the per-decision Euclidean distance); 28 dB leaves
        // BCH(31,21,2) ample margin on this page.
        let snr_db = 28.0;
        let noisy = modulate::add_awgn(&iq, snr_db, 0xC0FFEE);

        let mut dec = FlexChannelDecoder::new(CHANNEL_RATE, 1200.0, baud).unwrap();
        let frames = dec.process(&noisy);
        assert!(
            frames.iter().any(|f| f.capcode == capcode
                && f.kind == FlexKind::Alpha
                && f.baud == 3200
                && f.text.starts_with("PAGE ME")),
            "synthetic 4-FSK AWGN demod @ {snr_db} dB SNR failed to recover the 3200 bps page; got {frames:?}"
        );
    }

    /// SYNTHETIC raw symbol-error / BER measurement at 6400 bps (4-FSK, 3200
    /// sym/s): modulate a known pseudo-random symbol payload, add AWGN, run the
    /// symbol demod, align on Sync 1, and measure the raw per-dibit BER over the
    /// DATA region. Asserts it is low enough at a moderate SNR that BCH(31,21,2)
    /// can clean the residual. Purely synthetic (no real-RF 4-FSK IQ exists).
    #[test]
    fn demod_raw_ber_4fsk_6400_synth_iq() {
        let baud = 6400u32;
        let mode = demod::FlexMode::from_baud(baud).unwrap();
        // Build four phases of pseudo-random valid FLEX words.
        let mut phases = Vec::new();
        let mut lfsr = 0x1357u32;
        for _ in 0..mode.num_phases() {
            let mut ph = vec![0u32; frame::WORDS_PER_PHASE];
            for w in ph.iter_mut() {
                let mut data = 0u32;
                for _ in 0..21 {
                    let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                    lfsr = (lfsr >> 1) | (bit << 15);
                    data = (data << 1) | bit;
                }
                *w = bch::encode(data & 0x1F_FFFF);
            }
            phases.push(ph);
        }
        let fiw_word = bch::encode(0xF); // benign FIW (checksum-neutral data)
        let tx_syms = modulate::frame_symbols(
            600,
            mode,
            demod::A_CODE_3200_4,
            fiw_word,
            mode.sym_rate as usize * 25 / 1000,
            &phases,
        );
        let iq =
            modulate::modulate_symbols_iq(&tx_syms, CHANNEL_RATE, mode.sym_rate as f64, 600.0, 1.0);
        // 4-level 6400-bps random data exercises all four tones; 25 dB SNR keeps
        // the raw dibit BER well under the BCH-correctable 5% (≈0.9% measured).
        let snr_db = 25.0;
        let noisy = modulate::add_awgn(&iq, snr_db, 0x5EED_1234);

        let mut d = demod::SymbolDemod::new(mode.sym_rate as f64);
        let mut rx_syms = Vec::new();
        d.process(&noisy, &mut rx_syms);

        // Align on Sync 1.
        let sync_bits: Vec<u8> = rx_syms.iter().map(|&s| demod::symbol_sync_bit(s)).collect();
        let (off, inverted, rmode) = demod::find_sync_mode(&sync_bits, SYNC_MAX_ERR)
            .expect("4-FSK sync must lock in BER test");
        assert_eq!(rmode.baud(), 6400, "resolved wrong mode from A-code");

        // De-interleave both tx and rx DATA and compare dibits.
        let data_start = off + 64 + 48 + mode.sym_rate as usize * 25 / 1000;
        let n_data = demod::data_symbols(mode.sym_rate);
        assert!(data_start + n_data <= rx_syms.len(), "rx too short");
        let rx_phases =
            demod::deinterleave_phases(&rx_syms[data_start..data_start + n_data], rmode, inverted);

        let mut errors = 0usize;
        let mut total = 0usize;
        for (tx_ph, rx_ph) in phases.iter().zip(rx_phases.iter()) {
            for (&t, &r) in tx_ph.iter().zip(rx_ph.iter()) {
                errors += (t ^ r).count_ones() as usize;
                total += 32;
            }
        }
        let ber = errors as f64 / total.max(1) as f64;
        assert!(total > 5000, "too few bits compared ({total})");
        assert!(
            ber < 0.05,
            "6400 bps 4-FSK @ {snr_db} dB: raw BER {ber:.4} too high ({errors}/{total})"
        );
    }
    /// Words of real P2000 pages (multimon-ng sample): the 10-bit fragment
    /// check in the header is the ones' complement of the byte sum.
    #[test]
    fn alpha_header_check_matches_real_pages() {
        // "test" page, capcode 1120103: header, signature word, one content word.
        let body = [0x0019a8, 0x197a3f, 0x00fa73];
        let h = parse_alpha_header(&body).unwrap();
        assert!(h.check_ok);
        assert!(!h.continued);
        assert_eq!(h.fragment, 3);
        assert_eq!(decode_alpha_offair_full(&body).0, "test");
        // One bit off in the body breaks the check.
        let bad = [0x0019a8, 0x197a3f, 0x00fa72];
        assert!(!parse_alpha_header(&bad).unwrap().check_ok);
    }

    /// A continuation fragment (number 0) has no signature character: its
    /// first word is three text characters ("nmo" + "nd." of capcode 1400141).
    #[test]
    fn continuation_fragment_keeps_first_character() {
        let body = [0x0000d5, 0x1bf6ee, 0x0bb26e];
        let (text, h) = decode_alpha_offair_full(&body);
        let h = h.unwrap();
        assert!(h.check_ok);
        assert_eq!(h.fragment, 0);
        assert!(!h.continued);
        assert_eq!(text, "nmond.");
    }

    fn page(capcode: u32, frame: u8, text: &str, header: Option<AlphaHeader>) -> FlexFrame {
        FlexFrame {
            capcode,
            long_address: false,
            cycle: 0,
            frame,
            baud: 1600,
            kind: FlexKind::Alpha,
            page_type: PageType::Alphanumeric,
            text: text.into(),
            fec_corrected: 0,
            raw: Vec::new(),
            header,
            fragments: 1,
            incomplete: false,
            group: Vec::new(),
            instruction: None,
        }
    }

    fn hdr(fragment: u8, continued: bool) -> Option<AlphaHeader> {
        Some(AlphaHeader { check_ok: true, continued, fragment, number: 0 })
    }

    #[test]
    fn assembler_joins_fragments_across_frames() {
        let mut a = Assembler::default();
        let mut out = Vec::new();
        a.push(page(1400141, 12, "Test: Rij", hdr(3, true)), &mut out);
        a.push(page(1400311, 13, "other", hdr(3, false)), &mut out);
        assert_eq!(out.len(), 1);
        a.push(page(1400141, 13, "nmond.", hdr(0, false)), &mut out);
        assert_eq!(out.len(), 2);
        let joined = &out[1];
        assert_eq!(joined.text, "Test: Rijnmond.");
        assert_eq!(joined.fragments, 2);
        assert_eq!(joined.frame, 13);
        assert!(!joined.incomplete);
    }

    #[test]
    fn assembler_emits_lost_tail_as_incomplete() {
        let mut a = Assembler::default();
        let mut out = Vec::new();
        a.push(page(1400141, 12, "Test: Rij", hdr(3, true)), &mut out);
        a.push(page(1400311, 20, "later", hdr(3, false)), &mut out);
        assert_eq!(out.len(), 2);
        assert!(out[0].incomplete);
        assert_eq!(out[0].text, "Test: Rij");
        let mut b = Assembler::default();
        let mut out = Vec::new();
        b.push(page(1, 12, "Head", hdr(3, true)), &mut out);
        assert!(out.is_empty());
        let left = b.flush();
        assert_eq!(left.len(), 1);
        assert!(left[0].incomplete);
    }

    #[test]
    fn group_message_lists_assigned_pagers() {
        // The real P2000 instruction vector 0x08a01c: slot 4, frame 40.
        let viw = 0x08a01cu32;
        assert_eq!(PageType::from_viw(viw), PageType::ShortInstruction);
        let ins = ShortInstruction { temp: ((viw >> 17) & 0xF) as u8, frame: ((viw >> 10) & 0x7F) as u8 };
        assert_eq!((ins.temp, ins.frame), (4, 40));
        let mut a = Assembler::default();
        let mut out = Vec::new();
        for cap in [1420033, 1420999] {
            let mut p = page(cap, 39, "", None);
            p.kind = FlexKind::Tone;
            p.instruction = Some(ins);
            a.push(p, &mut out);
        }
        assert!(out.is_empty(), "instructions are not pages");
        // Temporary address 4 decodes as a one-word address.
        let addr = frame::decode_address(frame::TEMP_ADDRESS_FIRST + 4, 0);
        assert!(!addr.long);
        assert_eq!(addr.capcode, 2029572);
        a.push(page(addr.capcode, 40, "A2 AMBU 17133", hdr(3, false)), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].group, vec![1420033, 1420999]);
        let src = Provenance {
            station: xng_types::StationIdentity::new("XX-TEST-FLEX"),
            app: xng_types::AppInfo::xng(),
            sdr: None,
            channel: None,
        };
        let m = to_message(&out[0], 169_650_000, -20.0, src);
        let MessageBody::Flex { details, .. } = m.body else { panic!() };
        assert_eq!(details["temp_address"], 4);
        assert_eq!(details["group"], serde_json::json!([1420033, 1420999]));
    }


    /// A real-FLEX 6400 bps frame as sent: Sync 1 and FIW at 1600 sym/s, then
    /// Sync 2 and data at 3200 sym/s.
    fn two_clock_6400_iq(frame_no: u32, capcode: u32) -> Vec<Complex<f32>> {
        let mut words = build_numeric_frame(capcode, 1, frame_no, &[1, 2, 3, 4, 5]);
        // A busy frame: the timing search needs words that aren't idle.
        for (k, w) in words.iter_mut().enumerate().skip(5) {
            *w = bch::encode((k as u32 * 23_456) & 0x1F_FFFF);
        }
        let phases = vec![words[1..].to_vec(); 4];
        let slow = demod::FlexMode::from_baud(3200).unwrap();
        let fast = demod::FlexMode::from_baud(6400).unwrap();
        let head = modulate::frame_symbols(64, slow, demod::A_CODE_3200_4, words[0], 0, &[]);
        let head = &head[..64 + 64 + 16 + 32];
        let mut tail: Vec<u8> = (0..80).map(|i| if i % 2 == 0 { 3 } else { 0 }).collect();
        // Phases C and D arrive with the opposite polarity (`recover_data_phases`).
        let data = modulate::interleave_phases(fast, &phases);
        tail.extend(data.iter().enumerate().map(|(i, &s)| if i % 2 == 1 { 3 - s } else { s }));
        let mut iq = modulate::modulate_symbols_iq(head, CHANNEL_RATE, 1600.0, 0.0, 1.0);
        iq.extend(modulate::modulate_symbols_iq(&tail, CHANNEL_RATE, 3200.0, 0.0, 1.0));
        modulate::add_awgn(&iq, 30.0, frame_no as u64 + 1)
    }

    #[test]
    fn auto_lanes_stay_one_frame_long() {
        let noise = modulate::add_awgn(&vec![Complex::new(0.1, 0.0); 64_000], 0.0, 7);
        let mut dec = FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0).unwrap();
        for _ in 0..10 {
            dec.process(&noise);
            let LaneMode::Auto { lanes, .. } = &dec.mode else { panic!("auto") };
            for lane in lanes {
                assert!(lane.stream.len() <= 3_008 && lane.iq.len() <= 118_880, "{} bps lane", lane.baud);
            }
        }
    }

    #[test]
    fn every_6400_frame_is_found_at_any_chunk_size() {
        let mut iq = Vec::new();
        for n in 0..4 {
            iq.extend(two_clock_6400_iq(n, 500_000 + n));
        }
        iq.extend(vec![Complex::new(0.0, 0.0); 4_000]);
        for chunk in [1_747, 7_000, 64_000, iq.len()] {
            let mut dec = FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0).unwrap();
            let caps: Vec<u32> = iq.chunks(chunk).flat_map(|c| dec.process(c)).map(|f| f.capcode).collect();
            // All four phases carry the page. The timing search can settle one
            // symbol late, which only swaps phases, so look for each page rather
            // than for an exact list.
            for want in 500_000..500_004 {
                assert!(caps.contains(&want), "chunks of {chunk}: no {want} in {caps:?}");
            }
        }
    }
}
