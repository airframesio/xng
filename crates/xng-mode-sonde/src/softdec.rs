//! Soft-decision RS41 frame decoding.
//!
//! Takes a [`SoftFrame`] from [`crate::soft`] and recovers the frame with
//! more than hard Reed-Solomon decoding can:
//!
//! 1. **Hard decode.** Hard bytes, de-whiten, RS(255,231) per codeword.
//! 2. **Erasure retries.** A codeword that fails is decoded again with its
//!    least confident bytes marked as erasures (2, 4, ... 24 of them). The
//!    code corrects `v` errors and `e` erasures when `2v + e <= 24`, so when
//!    the bad bytes are among the weak ones up to 24 can be fixed instead of
//!    12. Every candidate is checked with the sub-block CRCs, so a wrong
//!    correction is not emitted.
//! 3. **What the sonde said before.** Much of an RS41 frame repeats: block
//!    ids and lengths, the serial, firmware fields, padding, the GPS week.
//!    Bytes that held the same value in the last good frames, plus values
//!    that follow from them (frame number and GPS time advance by one per
//!    second, the calibration block for the predicted calibration index),
//!    are filled in before a second round of erasure retries. They are
//!    hints only: the result must still be a valid codeword and pass the
//!    CRCs.

use crate::frame::{
    decode_frame, MAX_FRAME_LEN, POS_CAL_DATA, POS_FRAME_NB, POS_GPS_ITOW, POS_SONDE_ID,
};
use crate::rs::{Rs41Rs, RsResult, N, R};
use crate::soft::SoftFrame;
use crate::{whitening, Decoded, CHANNEL_RATE};

/// Calibration sub-frames per cycle (index 0x00..0x32).
const CAL_FRAMES: usize = 51;
const CAL_LEN: usize = 16;
/// Erasure counts tried on a failing codeword.
const ERASURE_STEPS: [usize; 12] = [2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24];
/// Equal values in this many consecutive good frames make a byte a hint.
const STABLE_RUN: u8 = 2;
/// Predictions (frame number, GPS time, calibration index) are used for
/// this long after the last good frame.
const PREDICT_SECONDS: f64 = 600.0;

/// What earlier good frames from this channel say about the next one.
struct History {
    value: Vec<u8>,
    run: Vec<u8>,
    len: usize,
    serial: [u8; 8],
    last_sample: u64,
    last_frame_num: u16,
    last_tow_ms: Option<u32>,
    last_cal_index: u8,
    cal: Vec<Option<[u8; CAL_LEN]>>,
    valid: bool,
}

impl History {
    fn new() -> Self {
        History {
            value: vec![0; MAX_FRAME_LEN],
            run: vec![0; MAX_FRAME_LEN],
            len: 0,
            serial: [0; 8],
            last_sample: 0,
            last_frame_num: 0,
            last_tow_ms: None,
            last_cal_index: 0,
            cal: vec![None; CAL_FRAMES],
            valid: false,
        }
    }

    fn learn(&mut self, wire: &[u8], d: &Decoded, sample_index: u64) {
        let mut serial = [0u8; 8];
        serial.copy_from_slice(&wire[POS_SONDE_ID..POS_SONDE_ID + 8]);
        if self.valid && serial != self.serial {
            *self = History::new();
        }
        self.serial = serial;
        for (i, &b) in wire.iter().enumerate().take(MAX_FRAME_LEN) {
            if self.run[i] > 0 && self.value[i] == b {
                self.run[i] = self.run[i].saturating_add(1);
            } else {
                self.value[i] = b;
                self.run[i] = 1;
            }
        }
        self.len = wire.len();
        self.last_sample = sample_index;
        self.last_frame_num = d.frame.frame_num;
        self.last_tow_ms = d.frame.gps_time.map(|t| t.tow_ms);
        let idx = wire[POS_CAL_DATA];
        self.last_cal_index = idx;
        if (idx as usize) < CAL_FRAMES {
            let mut c = [0u8; CAL_LEN];
            c.copy_from_slice(&wire[POS_CAL_DATA + 1..POS_CAL_DATA + 1 + CAL_LEN]);
            self.cal[idx as usize] = Some(c);
        }
        self.valid = true;
    }

    /// Byte hints for a frame captured at `sample_index`: (position, value).
    fn hints(&self, sample_index: u64, len: usize) -> Vec<(usize, u8)> {
        let mut out = Vec::new();
        if !self.valid {
            return out;
        }
        for i in 8..len.min(self.len) {
            if self.run[i] >= STABLE_RUN {
                out.push((i, self.value[i]));
            }
        }
        let dt = sample_index.saturating_sub(self.last_sample) as f64 / CHANNEL_RATE;
        if dt > 0.5 && dt < PREDICT_SECONDS {
            let frames = dt.round() as u32;
            let fnum = self.last_frame_num.wrapping_add(frames as u16);
            out.push((POS_FRAME_NB, fnum as u8));
            out.push((POS_FRAME_NB + 1, (fnum >> 8) as u8));
            if let Some(tow) = self.last_tow_ms {
                let t = (tow as u64 + frames as u64 * 1000) % (7 * 86_400_000);
                for k in 0..4 {
                    out.push((POS_GPS_ITOW + k, (t >> (8 * k)) as u8));
                }
            }
            if (self.last_cal_index as usize) < CAL_FRAMES {
                let idx = (self.last_cal_index as usize + frames as usize) % CAL_FRAMES;
                out.push((POS_CAL_DATA, idx as u8));
                if let Some(c) = &self.cal[idx] {
                    for (k, &b) in c.iter().enumerate() {
                        out.push((POS_CAL_DATA + 1 + k, b));
                    }
                }
            }
        }
        out
    }
}

/// Which soft-decision stages run (all on by default; the switches exist
/// for benchmarking each stage's gain).
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions {
    /// Retry failing codewords with their weakest bytes erased.
    pub erasures: bool,
    /// Fill in bytes predicted from earlier good frames, then retry.
    pub hints: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            erasures: true,
            hints: true,
        }
    }
}

/// Soft-decision decoder for one channel (keeps that channel's history).
pub struct SoftDecoder {
    rs: Rs41Rs,
    history: History,
    options: DecodeOptions,
}

impl SoftDecoder {
    pub fn new() -> Self {
        Self::with_options(DecodeOptions::default())
    }

    pub fn with_options(options: DecodeOptions) -> Self {
        SoftDecoder {
            rs: Rs41Rs::new(),
            history: History::new(),
            options,
        }
    }

    /// Decode one soft frame. Returns a frame only when its STATUS block
    /// passes its CRC.
    pub fn decode(&mut self, sf: &SoftFrame) -> Option<Decoded> {
        let mut bytes = sf.hard_bytes();
        let mut conf = sf.byte_confidence();
        whitening::xor_mask(&mut bytes, 0);
        bytes[..8].copy_from_slice(&whitening::HEADER);

        let mut best = self.decode_bytes(&bytes, &conf);
        if self.options.hints
            && !best
                .as_ref()
                .is_some_and(|d| d.rs.ok() && d.frame.crc.status)
        {
            let hints = self.history.hints(sf.sample_index, bytes.len());
            if !hints.is_empty() {
                let mut changed = false;
                for &(p, v) in &hints {
                    if p < bytes.len() {
                        changed |= bytes[p] != v;
                        bytes[p] = v;
                        conf[p] = f32::INFINITY;
                    }
                }
                if changed {
                    if let Some(d) = self.decode_bytes(&bytes, &conf) {
                        if score(&d) > best.as_ref().map_or(0, score) {
                            best = Some(d);
                        }
                    }
                }
            }
        }

        let d = best?;
        if !d.frame.crc.status {
            return None;
        }
        if d.rs.ok() {
            let wire = d.wire_bytes.clone();
            self.history.learn(&wire, &d, sf.sample_index);
        }
        Some(d)
    }

    /// RS decode with erasure retries; best candidate by CRCs passed.
    fn decode_bytes(&self, bytes: &[u8], conf: &[f32]) -> Option<Decoded> {
        let mut cands: [Vec<([u8; N], usize)>; 2] = [Vec::new(), Vec::new()];
        let mut raw = [[0u8; N]; 2];
        for which in 0..2 {
            let (cw, pos) = self.rs.gather_with_positions(bytes, which);
            raw[which] = cw;
            let mut c = cw;
            if let Some(n) = self.rs.decode_errata(&mut c, &[]) {
                cands[which].push((c, n));
                continue;
            }
            // Weakest real bytes first; padding (pos None) is known.
            let mut order: Vec<(usize, f32)> = pos
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.map(|fp| (i, conf.get(fp).copied().unwrap_or(0.0))))
                .filter(|&(_, c)| c.is_finite())
                .collect();
            order.sort_by(|a, b| a.1.total_cmp(&b.1));
            let order: Vec<usize> = order.into_iter().map(|(i, _)| i).collect();
            let steps: &[usize] = if self.options.erasures {
                &ERASURE_STEPS
            } else {
                &[]
            };
            for &e in steps {
                if e > order.len() || e > R {
                    break;
                }
                let mut c = cw;
                if let Some(n) = self.rs.decode_errata(&mut c, &order[..e]) {
                    if !cands[which].iter().any(|(x, _)| *x == c) {
                        cands[which].push((c, n));
                    }
                }
            }
        }

        let opts = |w: usize| -> Vec<(Option<[u8; N]>, Option<usize>)> {
            if cands[w].is_empty() {
                vec![(None, None)]
            } else {
                cands[w].iter().map(|(c, n)| (Some(*c), Some(*n))).collect()
            }
        };
        let mut best: Option<Decoded> = None;
        for (c1, n1) in opts(0) {
            for (c2, n2) in opts(1) {
                let mut buf = bytes.to_vec();
                self.rs.scatter_codeword(&mut buf, 0, &c1.unwrap_or(raw[0]));
                self.rs.scatter_codeword(&mut buf, 1, &c2.unwrap_or(raw[1]));
                let Ok(frame) = decode_frame(&buf) else {
                    continue;
                };
                let d = Decoded {
                    rs: RsResult {
                        errors1: n1,
                        errors2: n2,
                    },
                    frame,
                    wire_bytes: buf,
                };
                if score(&d) > best.as_ref().map_or(0, score) {
                    let perfect = d.rs.ok()
                        && d.frame.crc.status
                        && d.frame.crc.ptu
                        && (d.frame.datetime.is_some()
                            || (d.frame.crc.gps_info && d.frame.crc.gps_pos));
                    best = Some(d);
                    if perfect {
                        return best;
                    }
                }
            }
        }
        best
    }
}

/// Rank candidates: CRCs passed, then both codewords valid.
fn score(d: &Decoded) -> u32 {
    let c = &d.frame.crc;
    let crcs = c.status as u32 * 4
        + c.ptu as u32
        + if d.frame.datetime.is_some() {
            2
        } else {
            c.gps_info as u32 + c.gps_pos as u32
        };
    crcs * 2 + d.rs.ok() as u32 + 1
}

impl Default for SoftDecoder {
    fn default() -> Self {
        Self::new()
    }
}
