//! End-to-end NAVTEX decode test.
//!
//! Builds a complete on-air-shaped interleaved DX/RX symbol stream for a
//! NAVTEX message and asserts the decoder reconstructs the header fields,
//! body text, and end marker.
//!
//! VERIFICATION: this is **not** an encode→decode loopback against a
//! private encoder. The interleaved stream is assembled from two external
//! facts only.
//!
//! Fact 1 — the CCIR 476 code for each character is taken verbatim from
//! the oracle alphabet table (fldigi `code_to_ltrs`/`code_to_figs` and
//! pd0wm `ALPHABET_LTRS`/`ALPHABET_FIGS`, which agree exactly).
//!
//! Fact 2 — the FEC-B interleave rule documented at arachnoid.com/JNX and
//! in fldigi (`fec_offset = pos - 35`, i.e. minus five 7-bit chars): the
//! RX copy is sent first and the DX copy of the same character follows
//! five interleaved slots later (verified against the NAUTICAL example).
//!
//! The decoder re-derives the text independently via its own table and
//! diversity logic, so a green test means the decode matches the external
//! spec — the spec-derived message vector is documented as such.

use xng_mode_navtex::ccir476::{
    CODE_FIGS, CODE_LTRS, CODE_TO_FIGS, CODE_TO_LTRS, CODE_ALPHA, CODE_REP,
};
use xng_mode_navtex::{decode_symbols, modulate, NavtexChannelDecoder, CHANNEL_RATE};

/// Look up the CCIR 476 code for a single LTRS-shift glyph, straight from
/// the oracle table (panics if not present, so a typo in the test fails
/// loudly rather than silently encoding garbage).
fn ltrs_code(c: char) -> u8 {
    CODE_TO_LTRS
        .iter()
        .position(|&g| g == c)
        .map(|i| i as u8)
        .unwrap_or_else(|| panic!("no LTRS code for {c:?}"))
}

fn figs_code(c: char) -> u8 {
    CODE_TO_FIGS
        .iter()
        .position(|&g| g == c)
        .map(|i| i as u8)
        .unwrap_or_else(|| panic!("no FIGS code for {c:?}"))
}

/// Convert ASCII message text into the linear sequence of CCIR 476 codes,
/// inserting LTRS/FIGS shift codes as needed. Uses only the oracle tables.
fn text_to_codes(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut figs = false;
    for ch in text.chars() {
        let up = ch.to_ascii_uppercase();
        // Is the char a letter-shift glyph or a figure-shift glyph?
        let in_ltrs = CODE_TO_LTRS.contains(&up);
        let in_figs = CODE_TO_FIGS.contains(&up);
        if in_ltrs && (!figs || !in_figs) {
            if figs {
                out.push(CODE_LTRS);
                figs = false;
            }
            out.push(ltrs_code(up));
        } else if in_figs {
            if !figs {
                out.push(CODE_FIGS);
                figs = true;
            }
            out.push(figs_code(up));
        } else {
            panic!("char {ch:?} not in CCIR 476 alphabet");
        }
    }
    out
}

/// Interleave a linear code sequence into the on-air DX/RX FEC-B stream,
/// using the exact layout verified against the published NAUTICAL example:
/// RX copies on even slots, DX copies on odd slots, and the DX copy of a
/// character sits exactly five slots (`FEC_DISTANCE`) after its RX copy.
///
/// Concretely, character `k` (0-indexed) is placed at RX slot `2k` and DX
/// slot `2k + 5`. Slots not yet carrying data are phasing: RX phasing is
/// `rep`, DX phasing is `alpha`. The first data DX therefore lands at slot
/// `5` (see [`FIRST_DATA_DX`]).
fn interleave_fec_b(codes: &[u8]) -> Vec<u8> {
    const D: usize = 5; // FEC distance in interleaved slots
    let n = codes.len();
    // We need slots 0 ..= 2*(n-1)+D, i.e. length 2*n - 1 + D.
    let len = 2 * n + D;
    let mut stream = vec![0u8; len];
    for (slot, s) in stream.iter_mut().enumerate() {
        // Default phasing: rep on even (RX) slots, alpha on odd (DX) slots.
        *s = if slot % 2 == 0 { CODE_REP } else { CODE_ALPHA };
    }
    for (k, &code) in codes.iter().enumerate() {
        stream[2 * k] = code; // RX copy (even)
        stream[2 * k + D] = code; // DX copy (odd), five slots later
    }
    stream
}

/// Slot index of the first data DX symbol produced by [`interleave_fec_b`]:
/// character 0's DX copy is at slot `0 + FEC_DISTANCE` = 5.
const FIRST_DATA_DX: usize = 5;

#[test]
fn decodes_full_navtex_message() {
    // Spec-derived example frame. Station 'C', subject 'A' (navigational
    // warning), message number 23, then a short body. CR/LF separators per
    // the IMO frame layout, terminated by NNNN.
    let frame = "ZCZC CA23\r\nNAVAREA WARNING\r\nNNNN";

    let codes = text_to_codes(frame);
    let stream = interleave_fec_b(&codes);

    // First data DX ('Z') is at slot FIRST_DATA_DX (= 5).
    let msg = decode_symbols(&stream, Some(FIRST_DATA_DX)).expect("decodes");

    assert!(msg.header_ok, "header should parse: {msg:?}");
    assert!(msg.end_ok, "NNNN end should be seen: {msg:?}");
    assert_eq!(msg.station, Some('C'));
    assert_eq!(msg.subject, Some('A'));
    assert_eq!(msg.subject_category.as_deref(), Some("Navigational warning"));
    assert_eq!(msg.message_number, Some(23));
    assert_eq!(msg.text, "NAVAREA WARNING");

    // JSON shape sanity.
    let json = msg.to_json();
    assert!(json.contains("\"station\":\"C\""));
    assert!(json.contains("\"subject\":\"A\""));
    assert!(json.contains("\"message_number\":23"));
    assert!(json.contains("\"text\":\"NAVAREA WARNING\""));
}

#[test]
fn auto_phase_lock_decodes_message() {
    // Same frame, but let find_phase locate the alignment instead of
    // passing first_dx. A few extra phasing symbols precede the data.
    let frame = "ZCZC EB07\r\nGALE\r\nNNNN";
    let codes = text_to_codes(frame);
    let mut stream = vec![CODE_ALPHA, CODE_REP, CODE_ALPHA, CODE_REP];
    stream.extend(interleave_fec_b(&codes));

    let msg = decode_symbols(&stream, None).expect("phase-locks and decodes");
    assert!(msg.header_ok, "{msg:?}");
    assert_eq!(msg.station, Some('E'));
    assert_eq!(msg.subject, Some('B'));
    assert_eq!(msg.message_number, Some(7));
    assert_eq!(msg.text, "GALE");
}

#[test]
fn fec_b_recovers_corrupt_dx_via_rx() {
    // Corrupt every DX copy in the body so only the time-diverse RX copy
    // can recover it. This proves the FEC-B diversity is doing the work,
    // not just a clean DX pass-through.
    let frame = "ZCZC CA23\r\nNAVAREA WARNING\r\nNNNN";
    let codes = text_to_codes(frame);
    let mut stream = interleave_fec_b(&codes);

    // Smash every odd (DX) slot to an invalid 3-of-7 code; the matching RX
    // copies on the even slots remain intact five slots earlier.
    const INVALID: u8 = 0b0000_0111; // three mark bits => not 4-of-7
    for slot in (FIRST_DATA_DX..stream.len()).step_by(2) {
        stream[slot] = INVALID;
    }

    let msg = decode_symbols(&stream, Some(FIRST_DATA_DX)).expect("decodes via RX");
    assert!(msg.header_ok, "{msg:?}");
    assert_eq!(msg.station, Some('C'));
    assert_eq!(msg.subject, Some('A'));
    assert_eq!(msg.message_number, Some(23));
    assert_eq!(msg.text, "NAVAREA WARNING");
}

#[test]
fn figures_shift_in_body() {
    // Body with digits exercises the FIGS shift handling end-to-end.
    let frame = "ZCZC FA12\r\nLAT 50 LON 10\r\nNNNN";
    let codes = text_to_codes(frame);
    let stream = interleave_fec_b(&codes);
    let msg = decode_symbols(&stream, Some(FIRST_DATA_DX)).expect("decodes");
    assert_eq!(msg.text, "LAT 50 LON 10");
    assert_eq!(msg.message_number, Some(12));
}

// ---------------------------------------------------------------------------
// Synthetic IQ demod validation.
//
// These build the on-air FSK waveform for a KNOWN spec-derived NAVTEX frame
// and run it through the real NavtexChannelDecoder (DDC + FSK discriminator +
// 100 Bd timing + 7-bit packing + the verified decode core), asserting the
// recovered header fields and body text. The modulate→demod path is
// SELF-GENERATED (see modulate.rs / PROVENANCE.md): the CCIR 476 symbol codes
// are oracle-anchored, the modulator just inverts the demod. The decode core
// stays oracle-anchored by the symbol-stream tests above.
// ---------------------------------------------------------------------------

/// Build the interleaved DX/RX symbol stream for `frame`, with leading
/// phasing pairs so the FEC-B phase finder has context.
fn frame_to_symbols(frame: &str) -> Vec<u8> {
    let codes = text_to_codes(frame);
    let mut stream = vec![CODE_REP, CODE_ALPHA, CODE_REP, CODE_ALPHA];
    stream.extend(interleave_fec_b(&codes));
    stream
}

#[test]
fn channel_decoder_recovers_message_from_synth_iq() {
    let frame = "ZCZC CA23\r\nNAVAREA WARNING\r\nNNNN";
    let symbols = frame_to_symbols(frame);

    // Modulate at channel rate, carrier centered (offset 0) so no DDC needed.
    let iq = modulate::burst_iq(&symbols, CHANNEL_RATE, 0.0, 0.8);

    let mut dec = NavtexChannelDecoder::new(CHANNEL_RATE, 0.0).expect("decoder");
    let frames = dec.process(&iq);

    assert!(!frames.is_empty(), "should recover a NAVTEX frame from synth IQ");
    let m = &frames[0].message;
    assert!(m.header_ok, "header should parse: {m:?}");
    assert_eq!(m.station, Some('C'));
    assert_eq!(m.subject, Some('A'));
    assert_eq!(m.subject_category.as_deref(), Some("Navigational warning"));
    assert_eq!(m.message_number, Some(23));
    assert_eq!(m.text, "NAVAREA WARNING");
    assert!(m.end_ok, "NNNN end should be seen: {m:?}");

    // dBFS level should be a finite, sane value for a unit-ish amplitude.
    assert!(dec.level_dbfs().is_finite());
}

#[test]
fn channel_decoder_recovers_with_carrier_offset_via_ddc_synth_iq() {
    // Off-center carrier in a wider capture: the DDC must mix it down and the
    // discriminator's DC tracker absorb the residual tuning error.
    let frame = "ZCZC EB07\r\nGALE WARNING IN FORCE\r\nNNNN";
    let symbols = frame_to_symbols(frame);

    let capture_rate = 24_000.0;
    let offset_hz = 3_000.0; // carrier 3 kHz off capture center
    let iq = modulate::burst_iq(&symbols, capture_rate, offset_hz, 0.7);

    let mut dec = NavtexChannelDecoder::new(capture_rate, offset_hz).expect("decoder");
    let frames = dec.process(&iq);

    assert!(!frames.is_empty(), "should recover through the DDC at an offset");
    let m = &frames[0].message;
    assert!(m.header_ok, "{m:?}");
    assert_eq!(m.station, Some('E'));
    assert_eq!(m.subject, Some('B'));
    assert_eq!(m.message_number, Some(7));
    assert_eq!(m.text, "GALE WARNING IN FORCE");
}

#[test]
fn to_message_emits_navtex_body_from_synth_iq() {
    use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

    // Station C, subject D (Search & rescue), serial 42.
    let frame = "ZCZC CD42\r\nSAR OPERATION\r\nNNNN";
    let symbols = frame_to_symbols(frame);
    let iq = modulate::burst_iq(&symbols, CHANNEL_RATE, 0.0, 0.9);

    let mut dec = NavtexChannelDecoder::new(CHANNEL_RATE, 0.0).expect("decoder");
    let frames = dec.process(&iq);
    assert!(!frames.is_empty());

    let msg = xng_mode_navtex::to_message(
        &frames[0],
        518_000,
        dec.level_dbfs(),
        Provenance {
            station: StationIdentity::new("TEST-NAVTEX"),
            app: AppInfo::xng(),
            sdr: None,
            channel: None,
        },
    );

    assert_eq!(msg.mode, Mode::Navtex);
    assert_eq!(msg.frequency_hz, 518_000);
    assert!(msg.decode.crc_ok, "fully framed ZCZC..NNNN should set crc_ok");
    assert!(msg.signal.rssi_db.is_some());
    assert!(msg.raw.is_some(), "wire symbols should travel as raw");
    match &msg.body {
        MessageBody::Navtex { kind, details } => {
            assert_eq!(kind, "D", "B2 subject indicator (subject letter of CD42)");
            assert_eq!(details["station"], "C");
            assert_eq!(details["subject"], "D");
            assert_eq!(details["subject_category"], "Search & rescue information, pirate warnings");
            assert_eq!(details["message_number"], 42);
            assert_eq!(details["text"], "SAR OPERATION");
        }
        other => panic!("expected MessageBody::Navtex, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Long runs: one channel, many messages.
// ---------------------------------------------------------------------------

/// Decode bits the way a live channel gets them, in `chunk`-sample pieces.
fn run(bits: &[u8], chunk: usize) -> Vec<xng_mode_navtex::NavtexMessage> {
    // Weak noise under the signal, strong noise where `bits` holds a 2.
    let mut seed = 1u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32 - 0.5
    };
    let mut iq = modulate::modulate_iq(bits, 24_000.0, 3_000.0, 0.8);
    let per_bit = iq.len() / bits.len();
    for (i, x) in iq.iter_mut().enumerate() {
        let n = num_complex::Complex::new(noise(), noise());
        *x = if bits[i / per_bit] == 2 { n } else { *x + n * 0.1 };
    }
    let mut dec = NavtexChannelDecoder::new(24_000.0, 3_000.0).unwrap();
    let mut out: Vec<_> = iq.chunks(chunk).flat_map(|c| dec.process(c)).collect();
    out.extend(dec.flush());
    out.into_iter()
        .inspect(|f| {
            // The symbols that go out with a message are that message's own.
            let again = decode_symbols(&f.symbols, None).expect("symbols decode");
            assert_eq!(again.message_number, f.message.message_number);
        })
        .map(|f| f.message)
        .collect()
}

fn on_air(frame: &str) -> Vec<u8> {
    // Phasing first, as on air, and a letter shift: noise may have read as one
    // to figures.
    let mut symbols = [CODE_REP, CODE_ALPHA].repeat(40);
    symbols.extend([CODE_LTRS; 6]);
    symbols.extend(frame_to_symbols(frame));
    modulate::symbols_to_bits(&symbols)
}

const CHUNKS: [usize; 4] = [655, 24_000, 1_000_000, usize::MAX];

#[test]
fn reports_every_message_once_whatever_the_chunk_size() {
    let mut bits = vec![2u8; 4_000];
    for n in 0..6 {
        bits.extend(on_air(&format!("ZCZC EA{n:02}\r\nBUOY {n} UNLIT\r\nNNNN\r\n")));
        // Stations follow each other at any bit alignment, some after silence.
        bits.extend(vec![2u8; [3, 0, 5_000, 12, 1, 0][n]]);
    }
    for chunk in CHUNKS {
        let got = run(&bits, chunk);
        let text: Vec<_> = got.iter().map(|m| (m.message_number, m.text.as_str(), m.end_ok)).collect();
        let want: Vec<_> = (0..6).map(|n| (Some(n as u8), format!("BUOY {n} UNLIT"))).collect();
        assert_eq!(text, want.iter().map(|(n, t)| (*n, t.as_str(), true)).collect::<Vec<_>>(), "chunks of {chunk}");
    }
}

#[test]
fn a_lost_end_marker_does_not_swallow_the_next_message() {
    let mut bits = on_air("ZCZC EA01\r\nFIRST\r\n");
    bits.extend(on_air("ZCZC EA02\r\nSECOND\r\n"));
    bits.extend(vec![2u8; 8_000]);
    bits.extend(on_air("ZCZC EA03\r\nTHIRD\r\nNNNN"));
    for chunk in CHUNKS {
        let got = run(&bits, chunk);
        assert_eq!(got.len(), 3, "chunks of {chunk}: {got:?}");
        assert_eq!((got[0].text.as_str(), got[0].end_ok), ("FIRST", false));
        // A few characters of noise may be read before the signal is judged gone.
        assert!(got[1].text.starts_with("SECOND") && got[1].text.len() < 20, "{:?}", got[1].text);
        assert_eq!((got[2].text.as_str(), got[2].end_ok), ("THIRD", true));
    }
}

#[test]
fn a_long_message_stays_whole() {
    let body = "WIND NORTH FORCE 7 ".repeat(150);
    let bits = on_air(&format!("ZCZC EA04\r\n{body}\r\nNNNN"));
    let got = run(&bits, 24_000);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].end_ok);
    assert_eq!(got[0].text, body.trim());
}
