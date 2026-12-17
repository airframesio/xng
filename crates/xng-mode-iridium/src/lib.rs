//! Native Iridium decode core (v1: single-channel burst decoder aimed at
//! the fixed ring-alert channel; see PROVENANCE.md and
//! docs/notes/IRIDIUM.md).

pub mod demod;
pub mod frame;
pub mod iip;
pub mod ira;
pub mod itl;
mod itl_tables;
pub mod gsm;
pub mod ms;
pub mod mtpos;
pub mod sbd;
pub mod u3;
pub mod voice;
pub mod wideband;
pub mod burstdemod;
pub mod modulate;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Channel rate (10 samples/symbol at 25 000 sym/s, as gr-iridium).
pub const CHANNEL_RATE: f64 = 250_000.0;
/// One-sided passband (one 40 kHz Iridium channel).
pub const CHANNEL_PASSBAND_HZ: f64 = 25_000.0;
/// The simplex ring-alert channel.
pub const RING_ALERT_HZ: u64 = 1_626_270_833;

pub struct IridiumChannelDecoder {
    ddc: Option<Ddc>,
    demod: demod::IridiumDemod,
    channel_buf: Vec<Complex<f32>>,
    sbd: sbd::SbdReassembler,
    pager: ms::PagerReassembler,
    samples_seen: u64,
}

impl IridiumChannelDecoder {
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, CHANNEL_RATE, freq_offset_hz, CHANNEL_PASSBAND_HZ)?)
        };
        Ok(Self {
            ddc,
            demod: demod::IridiumDemod::new(CHANNEL_RATE),
            channel_buf: Vec::new(),
            sbd: sbd::SbdReassembler::new(),
            pager: ms::PagerReassembler::new(),
            samples_seen: 0,
        })
    }

    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<ira::IridiumFrame> {
        self.process_with_offsets(input).into_iter().map(|(_, f)| f).collect()
    }

    /// Like [`process`](Self::process), with each frame's measured carrier
    /// offset from the channel center (Hz): Doppler plus receiver error.
    pub fn process_with_offsets(&mut self, input: &[Complex<f32>]) -> Vec<(f64, ira::IridiumFrame)> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        self.samples_seen += channel.len() as u64;
        let time = self.samples_seen as f64 / CHANNEL_RATE;
        let mut out = Vec::new();
        for burst in self.demod.process(channel) {
            let mut frames = Vec::new();
            handle_bits(
                &burst.bits,
                burst.soft.as_deref(),
                time,
                0.0,
                &mut self.sbd,
                &mut self.pager,
                &mut frames,
            );
            out.extend(frames.into_iter().map(|f| (burst.cfo_hz, f)));
        }
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Decode a demodulated burst bit stream (starting at the access code).
pub fn decode_bits(bits: &[u8]) -> Option<ira::IridiumFrame> {
    decode_bits_soft(bits, None)
}

/// Chase-2 soft-decode test-set exponent for the max-effort BCH path
/// (`bch_repair_soft`); 5 → 32 test patterns per block. The AWGN sweep in
/// `frame::tests` shows the per-block recovery rate plateauing by p≈5.
const SOFT_CHASE_P: usize = 5;

/// Decode a demodulated burst, optionally using per-bit soft reliabilities
/// (`soft`, parallel to `bits`) for the IRID-5 weak-frame recovery path: a UW
/// (access-code) error-correction pre-classify step plus Chase-2 soft-decision
/// BCH on the RA/IBC/MS blocks. When `soft` is `None` this is bit-identical to
/// the hard-decision decode (`decode_bits`), so default-effort behaviour is
/// unchanged.
pub fn decode_bits_soft(bits: &[u8], soft: Option<&[f32]>) -> Option<ira::IridiumFrame> {
    // UW pre-classify (IRID-5): snap a near-threshold access code to its exact
    // valid word so the data offset is correct even when the differential
    // access decode carried a few bit errors. Falls back to the strict
    // prefix-match when no soft path / no correction is wanted.
    let data = if bits.len() > 24 && bits[..24] == frame::ACCESS_DL[..] {
        &bits[24..]
    } else if bits.len() > 24 && bits[..24] == frame::ACCESS_UL[..] {
        &bits[24..]
    } else if soft.is_some() && frame::correct_access(bits, 5).is_some() {
        // Max-effort: accept a UW-correctable access code (≤5 of 24 bits). The
        // payload offset (24) is fixed; the downstream BCH/CRC still arbitrate.
        &bits[24..]
    } else {
        return None;
    };
    // Reliabilities for the post-access data bits (parallel to `data`).
    let rel: Option<&[f32]> = soft.and_then(|s| (s.len() >= 24).then(|| &s[24..]));
    match frame::classify(data) {
        frame::FrameKind::Ra => {
            let (payload, fixed) = match rel {
                Some(r) if r.len() >= data.len() && data.len() >= 96 => {
                    let (sblocks, srels) = frame::ra_blocks_soft(data, r);
                    // strip_fill on the bit blocks; keep reliabilities aligned by
                    // truncating to the same count.
                    let mut sb = sblocks;
                    let removed_pairs = frame::strip_fill(&mut sb) as usize;
                    let keep = sb.len();
                    let _ = removed_pairs;
                    let sr: Vec<Vec<f32>> = srels.into_iter().take(keep).collect();
                    frame::ecc_blocks_soft(&sb, &sr, frame::RINGALERT_BCH_POLY, SOFT_CHASE_P)
                }
                _ => {
                    let mut blocks = frame::ra_blocks(data);
                    frame::strip_fill(&mut blocks);
                    frame::ecc_blocks(&blocks, frame::RINGALERT_BCH_POLY)
                }
            };
            ira::parse_ra(&payload, fixed, bits)
        }
        frame::FrameKind::Bc => {
            // BCH(7,3) header: first 3 bits are the broadcast type.
            let bc_type = data[..3].iter().fold(0u32, |v, &b| (v << 1) | b as u32);
            let (payload, fixed) = match rel {
                Some(r) if r.len() >= data.len() && data.len() > 6 => {
                    let (blocks, rels) = frame::chunk_blocks_soft(data, r, 6);
                    frame::ecc_blocks_soft(&blocks, &rels, frame::RINGALERT_BCH_POLY, SOFT_CHASE_P)
                }
                _ => {
                    let mut blocks = Vec::new();
                    for chunk in data[6..].chunks_exact(64) {
                        let (o, e) = frame::de_interleave2(chunk);
                        blocks.push(o);
                        blocks.push(e);
                    }
                    frame::ecc_blocks(&blocks, frame::RINGALERT_BCH_POLY)
                }
            };
            if payload.is_empty() {
                return None;
            }
            Some(ira::parse_bc(bc_type, &payload, fixed, bits))
        }
        frame::FrameKind::Ms => {
            // After the 32-bit messaging header: 64-bit chunks, each a
            // 2-way symbol interleave of two BCH blocks (toolkit MS path).
            let payload = match rel {
                Some(r) if r.len() >= data.len() && data.len() > 32 => {
                    let (mut blocks, rels) = frame::chunk_blocks_soft(data, r, 32);
                    let removed = frame::strip_fill(&mut blocks) as usize;
                    let _ = removed;
                    let keep = blocks.len();
                    let rels: Vec<Vec<f32>> = rels.into_iter().take(keep).collect();
                    frame::ecc_blocks_soft(&blocks, &rels, frame::MESSAGING_BCH_POLY, SOFT_CHASE_P).0
                }
                _ => {
                    let mut blocks = Vec::new();
                    for chunk in data[32..].chunks_exact(64) {
                        let (o, e) = frame::de_interleave2(chunk);
                        blocks.push(o);
                        blocks.push(e);
                    }
                    frame::strip_fill(&mut blocks);
                    frame::ecc_blocks(&blocks, frame::MESSAGING_BCH_POLY).0
                }
            };
            let blocks21: Vec<Vec<u8>> =
                payload.chunks_exact(21).map(|c| c.to_vec()).collect();
            let f = ms::parse(&blocks21)?;
            Some(ira::IridiumFrame {
                kind: "msg",
                details: serde_json::to_value(&f).unwrap_or_default(),
                acars: None,
                raw_bits: bits.to_vec(),
            })
        }
        frame::FrameKind::Itl => {
            // Time-Location (satellite ranging broadcast): PRS-decode the
            // payload after the 96-bit header into satellite / plane /
            // message, falling back to a typed-but-unparsed frame if the
            // payload is too short or doesn't resolve.
            let details = match itl::decode_itl(&data[96..]) {
                Some(f) => serde_json::json!({
                    "type": "time-location",
                    "version": f.version,
                    "plane": f.plane,
                    "sat": f.sat,
                    "msg_type": f.msg_type,
                    "msg": f.msg,
                    "msg_types": f.types,
                }),
                None => serde_json::json!({
                    "type": "time-location",
                    "payload_bits": data.len().saturating_sub(96),
                }),
            };
            Some(ira::IridiumFrame { kind: "itl", details, acars: None, raw_bits: bits.to_vec() })
        }
        _ => None,
    }
}

/// Decode one demodulated burst's bit stream into frames, feeding DA
/// fragments through the SBD reassembler (shared by the single-channel
/// and wideband decoders).
fn handle_bits(
    bits: &[u8],
    soft: Option<&[f32]>,
    time: f64,
    freq: f64,
    sbd: &mut sbd::SbdReassembler,
    pager: &mut ms::PagerReassembler,
    out: &mut Vec<ira::IridiumFrame>,
) {
    // Drop degenerate idle/all-zero bursts up front. Their post-access bits
    // BCH-correct to the trivially-valid all-zero codeword, which would
    // otherwise surface as a false all-zero ring alert or an empty voice
    // frame (and the all-zero LCW decodes to ft=0). Every real frame
    // carries a roughly half-ones payload; an idle burst has almost none.
    let payload = if bits.len() > 24 { &bits[24..] } else { bits };
    let ones: usize = payload.iter().map(|&b| b as usize).sum();
    if ones * 10 < payload.len() {
        return;
    }
    if let Some(f) = decode_bits_soft(bits, soft) {
        // Multi-part pages: emit the assembled text when complete.
        if f.kind == "msg" {
            let body = serde_json::from_value::<ms::MsFrame>(f.details.clone())
                .ok()
                .and_then(|m| m.body);
            if let Some(b) = body {
                if let Some(full) = pager.push(&b, time) {
                    out.push(ira::IridiumFrame {
                        kind: "msg-complete",
                        details: serde_json::json!({ "ric": b.ric, "text": full }),
                        acars: None,
                        raw_bits: Vec::new(),
                    });
                }
            }
        }
        out.push(f);
        return;
    }
    if let Some(f) = lcw_traffic_frame(bits) {
        out.push(f);
        return;
    }
    // LCW-bearing duplex frames: DA (SBD data) → reassembly → SBD
    // transport → ACARS.
    if let Some((da, raw)) = decode_da_bits(bits) {
        let lcw = decode_lcw_bits(bits)
            .map(|(_, _, l2, l3)| lcw_descriptor(l2, l3))
            .unwrap_or(serde_json::Value::Null);
        out.push(ira::IridiumFrame {
            kind: "ida",
            details: serde_json::json!({
                "cont": da.continuation,
                "ctr": da.ctr,
                "len": da.len,
                "crc_ok": da.crc_ok,
                "bch_corrected": da.bch_corrected,
                "lcw": lcw,
                "data_hex": da.data[..da.len.min(20) as usize]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            }),
            acars: None,
            raw_bits: raw,
        });
        let ul = bits.len() >= 24 && bits[..24] == frame::ACCESS_UL[..];
        if let Some(msg) = sbd.push(&da, time, freq, ul) {
            out.push(ira::IridiumFrame {
                kind: msg.kind,
                details: msg.details.clone(),
                acars: msg.acars,
                raw_bits: Vec::new(),
            });
        }
    }
}

/// Wideband decoder: hunts bursts across the whole capture (no channel
/// list needed) and decodes them through the same frame/SBD chain.
/// Returns each frame with the burst's frequency offset from the
/// capture center.
pub struct IridiumWidebandDecoder {
    wb: wideband::IridiumWideband,
    sbd: sbd::SbdReassembler,
    pager: ms::PagerReassembler,
    samples_seen: u64,
    input_rate: f64,
    level: f32,
    /// Block weights for the signal-level average (see `track_level`).
    level_w: Vec<f32>,
    level_decay: f32,
}

/// Signal-level average: level += LEVEL_ALPHA·(|x|² − level) per sample.
const LEVEL_ALPHA: f64 = 1e-5;
/// Samples per closed-form step of that average.
const LEVEL_BLOCK: usize = 4096;

impl IridiumWidebandDecoder {
    /// `input_rate` is the wideband capture rate; per sub-channel DDCs resample
    /// to the 250 kHz channel rate when it is not an integer divisor.
    pub fn new(input_rate: f64) -> Result<Self, String> {
        Ok(Self {
            wb: wideband::IridiumWideband::new(input_rate)?,
            sbd: sbd::SbdReassembler::new(),
            pager: ms::PagerReassembler::new(),
            samples_seen: 0,
            input_rate,
            level: 0.0,
            // Over a block of B samples the per-sample average unrolls to
            // level_B = (1-a)^B·level_0 + Σ_i a(1-a)^(B-1-i)·|x_i|².
            level_w: (0..LEVEL_BLOCK)
                .map(|i| (LEVEL_ALPHA * (1.0 - LEVEL_ALPHA).powi((LEVEL_BLOCK - 1 - i) as i32)) as f32)
                .collect(),
            level_decay: (1.0 - LEVEL_ALPHA).powi(LEVEL_BLOCK as i32) as f32,
        })
    }

    /// Feed wideband IQ. Bursts demodulate on the worker pool, so the frames
    /// returned may come from earlier calls; each carries the signal level
    /// (dBFS) of the call that finished its burst. `finish` returns the rest.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<(f64, f32, ira::IridiumFrame)> {
        self.track_level(input);
        self.samples_seen += input.len() as u64;
        let time = self.samples_seen as f64 / self.input_rate;
        let bursts = self.wb.process_stamped(input, (time, self.level_dbfs()));
        self.decode(bursts)
    }

    /// End of stream: wait for the bursts still demodulating and decode them.
    pub fn finish(&mut self) -> Vec<(f64, f32, ira::IridiumFrame)> {
        let bursts = self.wb.finish();
        self.decode(bursts)
    }

    fn decode(&mut self, bursts: Vec<(wideband::Stamp, wideband::WidebandBurst)>) -> Vec<(f64, f32, ira::IridiumFrame)> {
        let mut out = Vec::new();
        for ((time, level), burst) in bursts {
            // Prefer the matched-filter alternate whenever it yields a valid
            // frame — that's where the weak-burst IDA yield comes from. Fall
            // back to the unfiltered primary when the alternate is invalid
            // (a clean strong burst the matched filter would corrupt, or no
            // alternate). Exactly one SBD-reassembler feed per burst.
            // Soft reliabilities are parallel to the primary `bits`; they only
            // apply when we decode the primary (the matched-filter alternate is
            // a separately demodulated stream with its own — absent — soft data).
            let (bits, soft): (&[u8], Option<&[f32]>) = match &burst.alt_bits {
                Some(alt) if bits_valid(alt) => (alt.as_slice(), None),
                _ => (burst.bits.as_slice(), burst.soft.as_deref()),
            };
            let mut frames = Vec::new();
            handle_bits(
                bits,
                soft,
                time,
                burst.offset_hz,
                &mut self.sbd,
                &mut self.pager,
                &mut frames,
            );
            // Diagnostics: XNG_IRIDIUM_EMIT_TIME puts the burst's sample time
            // (seconds from stream start, to the read chunk) in its details.
            let emit_time = std::env::var("XNG_IRIDIUM_EMIT_TIME").is_ok();
            out.extend(frames.into_iter().map(|mut f| {
                if emit_time {
                    if let Some(d) = f.details.as_object_mut() {
                        d.insert("t_s".into(), serde_json::json!(time));
                    }
                }
                (burst.offset_hz, level, f)
            }));
        }
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// See [`wideband::IridiumWideband::set_shed_load`].
    pub fn set_shed_load(&mut self, on: bool) {
        self.wb.set_shed_load(on);
    }

    /// The capture rate this decoder was built for.
    pub fn input_rate(&self) -> f64 {
        self.input_rate
    }

    /// True while the decoder lightens its work to keep up.
    pub fn lightened(&self) -> bool {
        self.wb.lightened()
    }

    /// See [`wideband::IridiumWideband::set_capture_center`].
    pub fn set_capture_center(&mut self, hz: f64) {
        self.wb.set_capture_center(hz);
    }

    /// The per-sample level average, a whole block at a time where it can be:
    /// a weighted sum the compiler vectorizes instead of one dependent update
    /// per input sample. Same average, different rounding.
    fn track_level(&mut self, input: &[Complex<f32>]) {
        const W: usize = 8;
        let mut blocks = input.chunks_exact(LEVEL_BLOCK);
        for blk in &mut blocks {
            let mut acc = [0.0f32; W];
            for (xs, ws) in blk.chunks_exact(W).zip(self.level_w.chunks_exact(W)) {
                for l in 0..W {
                    acc[l] += ws[l] * xs[l].norm_sqr();
                }
            }
            self.level = self.level_decay * self.level + acc.iter().sum::<f32>();
        }
        for x in blocks.remainder() {
            self.level += LEVEL_ALPHA as f32 * (x.norm_sqr() - self.level);
        }
    }
}

/// Does this burst's bits yield a valid frame — a recognized simplex frame, an
/// LCW traffic frame, or a CRC-OK IDA? Used to choose between the unfiltered
/// bits and the matched-filter alternate without feeding the SBD reassembler.
fn bits_valid(bits: &[u8]) -> bool {
    decode_bits(bits).is_some()
        || lcw_traffic_frame(bits).is_some()
        || decode_da_bits(bits).map_or(false, |(da, _)| da.crc_ok)
}

/// Decode an LCW-bearing burst's DA frame, if it is one (ft == 2).
pub fn decode_da_bits(bits: &[u8]) -> Option<(frame::DaFrame, Vec<u8>)> {
    let (ft, data, _, _) = decode_lcw_bits(bits)?;
    if ft != 2 {
        return None;
    }
    let da = frame::decode_da(&data[46..])?;
    Some((da, bits.to_vec()))
}

/// Classify an LCW-bearing duplex burst: returns the LCW frame type and
/// the post-access-code data bits.
fn decode_lcw_bits(bits: &[u8]) -> Option<(u8, &[u8], u32, u32)> {
    let data = if bits.len() > 24 && bits[..24] == frame::ACCESS_DL[..] {
        &bits[24..]
    } else if bits.len() > 24 && bits[..24] == frame::ACCESS_UL[..] {
        &bits[24..]
    } else {
        return None;
    };
    // Do NOT gate on the strict zero-syndrome `classify() == Lw`: real
    // off-air LCWs routinely carry a few bit errors, which that check
    // rejects outright (the burst then drops as Unknown). `decode_lcw`
    // already BCH-corrects all three LCW components — accept it when the
    // correction is light. Heavy correction means it isn't really an LCW
    // frame. The 24-bit access code has already confirmed a genuine burst,
    // and the frame type is validated by the callers (voice/ip/sync/DA),
    // with a CRC on the DA path.
    let (ft, lcw2, lcw3, errs) = frame::decode_lcw(data)?;
    // DA (ft=2) carries ACARS/SBD and is CRC-protected downstream, so a bad
    // LCW correction is caught there — give it the BCH's full reach. The
    // CRC-less classes (voice/IP/sync) get a tight bound so a noisy LCW
    // can't fabricate them.
    let max_errs = if ft == 2 { 6 } else { 2 };
    if errs > max_errs {
        return None;
    }
    Some((ft, data, lcw2, lcw3))
}

/// Decode the LCW (Link Control Word) control fields carried by every
/// duplex burst: the control type (maint / acchl / hndof / rsrvd) and its
/// per-code sub-fields (iridium-toolkit `bitsparser` LCW decode). `lcw2`
/// is the 6-bit `[lcw_ft(2) | lcw_code(4)]` word; `lcw3` is 21 bits.
fn lcw_descriptor(lcw2: u32, lcw3: u32) -> serde_json::Value {
    let lcw_ft = (lcw2 >> 4) & 0x3;
    let lcw_code = lcw2 & 0xF;
    // Extract string-index range [a,b) from the 21-bit MSB-first lcw3.
    let f = |a: usize, b: usize| (lcw3 >> (21 - b)) & ((1u32 << (b - a)) - 1);
    let (ty, code): (&str, serde_json::Value) = match lcw_ft {
        0 => (
            "maint",
            match lcw_code {
                6 => serde_json::json!("geoloc"),
                15 => serde_json::json!("<silent>"),
                12 => serde_json::json!({"code":"maint[1]","lqi": f(19,21), "power": f(16,19)}),
                0 => serde_json::json!({"code":"sync","status": f(1,2), "dtoa": f(3,13), "dfoa": f(13,21)}),
                3 => serde_json::json!({"code":"maint[2]","lqi": f(1,3), "power": f(3,6), "f_dtoa": f(6,13), "f_dfoa": f(13,20)}),
                1 => serde_json::json!({"code":"switch","dtoa": f(3,13), "dfoa": f(13,21)}),
                c => serde_json::json!(format!("rsrvd({c})")),
            },
        ),
        1 => (
            "acchl",
            if lcw_code == 1 {
                serde_json::json!("acchl")
            } else {
                serde_json::json!(format!("rsrvd({lcw_code})"))
            },
        ),
        2 => (
            "hndof",
            match lcw_code {
                // Handoff candidate: one entry of the handoff candidate list
                // (the layout Iridium's Pilot/OpenPort firmware parses, 9 bits
                // further in): list index, neighbour beam (63 = empty slot),
                // the BCCH sub-band to scan for it and where the candidate
                // satellite sits (`location`). The toolkit prints the same 21
                // bits as two hex fields; `raw` keeps them. Bit 1 is not an
                // inter-satellite flag: it is set for most same-satellite
                // candidates, so it is surfaced as `bit1`, meaning unknown.
                12 => {
                    let beam = f(5, 11);
                    let mut c = serde_json::json!({
                        "code": "handoff_cand",
                        "raw": format!("{:06x}", f(0, 21)),
                        "index": f(2, 5),
                        "bit1": f(1, 2),
                        "empty": beam == 63,
                    });
                    if beam != 63 {
                        let loc = f(17, 21);
                        c["beam"] = beam.into();
                        c["slot_flag"] = f(11, 12).into();
                        c["bcch_sub_band"] = f(12, 17).into();
                        c["location"] = loc.into();
                        if let Some(name) = HANDOFF_LOCATIONS.get(loc as usize) {
                            c["location_name"] = (*name).into();
                        }
                    }
                    c
                }
                // Handoff response/command: uplink then downlink sub-band, then
                // the carrier within the sub-band (Pilot FUN_00039bc0 feeds
                // the first to the transmit synthesizer, the second to receive).
                3 => serde_json::json!({
                    "code": "handoff_resp",
                    "cand": if f(2,3) == 1 { "S" } else { "P" },
                    "denied": f(3,4), "ref": f(4,5), "slot": 1 + f(6,8),
                    "uplink_sub_band": f(8,13), "downlink_sub_band": f(13,18), "channel": f(18,21),
                }),
                15 => serde_json::json!("<silent>"),
                c => serde_json::json!(format!("rsrvd({c})")),
            },
        ),
        _ => ("rsrvd", serde_json::json!(format!("<{lcw_code}>"))),
    };
    serde_json::json!({ "type": ty, "code": code })
}

/// Tag the non-DA duplex traffic classes by LCW frame type and attach the
/// decoded LCW control word. Frame type (`ft` from lcw1): 0 voice (AMBE
/// payload — codec proprietary), 1 IP data, 7 sync, 3 U3 (mission-control
/// in-band signalling), 6 U6; any other valid-LCW ft surfaces as a generic
/// `lcw` frame so no duplex burst is silently dropped. ft 2 (DA) returns
/// None so `decode_da_bits` handles it (→ ida + SBD).
pub fn lcw_traffic_frame(bits: &[u8]) -> Option<ira::IridiumFrame> {
    let (ft, data, lcw2, lcw3) = decode_lcw_bits(bits)?;
    let kind = match ft {
        0 => "voice",
        1 => "ip-data",
        7 => "sync",
        3 => "u3",
        6 => "u6",
        2 => return None,
        _ => "lcw",
    };
    let payload = &data[46..];
    let payload_hex: String = payload
        .chunks(8)
        .map(|c| {
            format!("{:02x}", c.iter().fold(0u8, |v, &b| (v << 1) | b))
        })
        .collect();
    let mut details = serde_json::json!({
        "payload_hex": payload_hex,
        "payload_bits": payload.len(),
        "lcw": lcw_descriptor(lcw2, lcw3),
    });
    // Record the raw frame type for the non-standard classes (U3/U6/other).
    if !matches!(ft, 0 | 1 | 7) {
        details["frame_ft"] = serde_json::json!(ft);
    }
    if ft == 0 {
        // Voice channel: run the VDA/VO6/VOD/VOZ/VOC classification
        // ladder and fold its result into the details.
        if let Some(serde_json::Value::Object(extra)) = voice::classify_voice(payload) {
            details.as_object_mut().unwrap().extend(extra);
        }
    } else if ft == 1 {
        // IP channel: IIP/IIQ/IIR frame classification.
        if let Some(serde_json::Value::Object(extra)) = iip::parse_ip_payload(payload) {
            details.as_object_mut().unwrap().extend(extra);
        }
    } else if ft == 3 {
        // U3 (mission-control in-band signalling): RS8/RS6 inner decode.
        if let serde_json::Value::Object(extra) = u3::parse_u3(payload) {
            details.as_object_mut().unwrap().extend(extra);
        }
    } else if ft == 7 {
        // Sync (ISY) channel: the 312-bit payload after the LCW is a constant
        // 0xAA byte pattern. iridium-toolkit's IridiumSYMessage slices it into
        // bytes and counts how many differ from 0xAA (`Sync=OK` when zero,
        // else `Sync=no errs=N`). Reproduce that exact metric; the
        // timing/frequency offsets ride in the LCW (the sync descriptor above).
        let errs = payload
            .chunks(8)
            .take(39) // 312 bits / 8 = 39 sync bytes
            .filter(|c| c.len() == 8)
            .filter(|c| c.iter().fold(0u8, |v, &b| (v << 1) | b) != 0xAA)
            .count();
        details["sync_errors"] = serde_json::json!(errs);
        details["sync_idle"] = serde_json::json!(errs == 0 && !payload.is_empty());
    }
    Some(ira::IridiumFrame {
        kind,
        details,
        acars: None,
        raw_bits: bits.to_vec(),
    })
}

/// Convert a decoded frame into the normalized message model.
pub fn to_message(
    f: &ira::IridiumFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    // SBD-carried ACARS surfaces as a first-class ACARS message (like
    // the HFDL/Aero carriers), so downstream consumers treat it as
    // ACARS traffic.
    let (body, crc_ok, errors) = match &f.acars {
        Some(b) => {
            // Keep the SBD header (MOMSN = mobile originated / MTMSN = mobile
            // terminated, IMEI, ...) on the transient link field for the
            // iridium-toolkit JSON feed (outputs::iridium_toolkit_json).
            let mut core = b.core.clone();
            core.link = Some(f.details.clone());
            (MessageBody::Acars(core), b.crc_ok, Some(b.parity_errors))
        }
        None => (
            MessageBody::Iridium { kind: f.kind.to_string(), details: f.details.clone() },
            true,
            None,
        ),
    };
    Message {
        mode: Mode::Iridium,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality { rssi_db: Some(level_dbfs), ..Default::default() },
        decode: DecodeQuality { crc_ok, fec_corrected: None, errors },
        body,
        raw: None,
        source,
    }
}

/// Handoff-candidate location names, in the order the Certus CX 2.4.5
/// firmware stores them (0x8049b478..). Off-air HCL entries use values 0..10,
/// with 0 (the same satellite) by far the most common, which fits; "Co"/"Cn"
/// are presumably co- and counter-rotating neighbouring planes.
const HANDOFF_LOCATIONS: [&str; 11] = [
    "Same_SV",
    "Inplane_Fore",
    "Inplane_Aft",
    "Xplane_Rt_Co_Fore",
    "Xplane_Lt_Co_Fore",
    "Xplane_Rt_Co_Aft",
    "Xplane_Lt_Co_Aft",
    "Xplane_Rt_Cn_Fore",
    "Xplane_Lt_Cn_Fore",
    "Xplane_Rt_Cn_Aft",
    "Xplane_Lt_Cn_Aft",
];
