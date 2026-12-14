//! One transmit/receive period of 12 kHz audio in, decoded messages out.
//!
//! Each pass: a spectrogram and a Costas-array search give candidate
//! (frequency, time) pairs; each candidate is brought to baseband at 32
//! samples per symbol, fine-aligned on its sync symbols, and turned into
//! soft bits several ways (one symbol at a time and jointly over two to
//! four symbols); the (174,91) code is decoded by belief propagation, then
//! by ordered statistics. Every decoded signal is rebuilt and subtracted
//! from the audio, and the next pass searches what is left.

use crate::ldpc::{self, Decoded};
use crate::message::{self, CallHash, Unpacked};
use crate::protocol::{gfsk, Protocol, SAMPLE_RATE};
use num_complex::Complex;
use rayon::prelude::*;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::collections::HashSet;
use std::f32::consts::TAU;
use std::sync::Arc;

type C32 = Complex<f32>;

/// Baseband samples per symbol.
const SPS2: usize = 32;

/// Decoder settings.
#[derive(Debug, Clone)]
pub struct Options {
    /// Lowest and highest tone-0 audio frequency searched, Hz.
    pub fmin_hz: f32,
    pub fmax_hz: f32,
    /// Search/subtract passes.
    pub max_passes: usize,
    /// Candidates examined per pass.
    pub max_candidates: usize,
    /// Ordered-statistics order (0 disables it; 2 or 3 otherwise).
    pub osd_order: usize,
    /// Also try assuming the message is a CQ (first 29 bits known).
    pub ap_cq: bool,
    /// Lowest sync score (relative to the band median) kept as a candidate.
    pub sync_min: f32,
    /// Belief-propagation states (after 1, 2, 3 iterations) also given to
    /// ordered-statistics decoding, 0..=3.
    pub osd_snapshots: usize,
    /// Soft-bit variants given to ordered-statistics decoding, 1..=6.
    pub osd_sets: usize,
    /// Look again for stations heard in the last two periods.
    pub history: bool,
    /// Match strength (standard deviations above chance) a history
    /// hypothesis needs.
    pub history_z: f32,
}

impl Options {
    /// Deepest search: for recordings and machines with time to spare.
    pub fn max() -> Self {
        Self {
            fmin_hz: 100.0,
            fmax_hz: 5000.0,
            max_passes: 4,
            max_candidates: 600,
            osd_order: 3,
            ap_cq: true,
            sync_min: 1.15,
            osd_snapshots: 3,
            osd_sets: 6,
            history: true,
            history_z: 5.0,
        }
    }

    /// Lighter search for live use on small machines.
    pub fn live() -> Self {
        Self {
            fmin_hz: 100.0,
            fmax_hz: 5000.0,
            max_passes: 3,
            max_candidates: 200,
            osd_order: 2,
            ap_cq: true,
            sync_min: 1.3,
            osd_snapshots: 1,
            osd_sets: 3,
            history: true,
            history_z: 5.0,
        }
    }
}

impl Options {
    /// The deepest search worth its cost for `protocol`. FT4's shorter
    /// frame gains nothing from the extra ordered-statistics inputs that
    /// pay off in FT8, so it runs fewer of them.
    pub fn max_for(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Ft8 => Self::max(),
            Protocol::Ft4 => Self {
                osd_sets: 4,
                osd_snapshots: 0,
                sync_min: 1.2,
                ..Self::max()
            },
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::max()
    }
}

/// What a decode relied on besides the signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Aid {
    /// Nothing: the code alone.
    None,
    /// The first 29 bits were assumed to be a plain CQ.
    Cq,
    /// One of the messages a station heard in the last two periods was
    /// expected to send.
    History,
}

/// Memory carried from one period to the next: callsigns heard, and who
/// was heard where.
#[derive(Debug, Default, Clone)]
pub struct Session {
    pub hash: CallHash,
    /// (slot, decodes) for the last few periods.
    past: Vec<(i64, Vec<Heard>)>,
    /// Last grid each station sent, by its 28-bit call field.
    grids: std::collections::HashMap<u32, u32>,
}

#[derive(Debug, Clone)]
struct Heard {
    bits77: u128,
    f0: f32,
    start: f32,
}

/// A station to look for again and the messages it may send.
struct Prior {
    f0: f32,
    start: f32,
    messages: Vec<u128>,
}

const G_BLANK: u32 = 32_401;
const G_RRR: u32 = 32_402;
const G_RR73: u32 = 32_403;
const G_73: u32 = 32_404;
/// "RR73" is normally sent as the grid square of that name.
const G_RR73_GRID: u32 = 32_373;

fn std_fields(bits: u128) -> Option<(u32, u32, u32)> {
    // Standard message without suffixes: (first call, second call, grid/report field).
    if bits & 7 != 1 || (bits >> 48) & 1 != 0 || (bits >> 19) & 1 != 0 {
        return None;
    }
    Some((
        ((bits >> 49) & 0xfff_ffff) as u32,
        ((bits >> 20) & 0xfff_ffff) as u32,
        ((bits >> 3) & 0x7fff) as u32,
    ))
}

fn std_message(a: u32, b: u32, r: bool, g: u32) -> u128 {
    (a as u128) << 49 | (b as u128) << 20 | (r as u128) << 18 | (g as u128) << 3 | 1
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    fn remember(&mut self, slot: i64, out: &[Decode]) {
        for d in out {
            if let Some((_, b, g)) = std_fields(d.bits77) {
                if g <= 32_400 && g != G_RR73_GRID && (d.bits77 >> 18) & 1 == 0 {
                    self.grids.insert(b, g);
                }
            }
        }
        self.past.retain(|(s, _)| *s > slot - 3 && *s < slot);
        self.past.push((
            slot,
            out.iter()
                .map(|d| Heard {
                    bits77: d.bits77,
                    f0: d.freq_hz,
                    start: d.start,
                })
                .collect(),
        ));
    }

    /// Stations heard two periods ago (the same half of the cycle) and not
    /// decoded now, each with the messages it may be sending.
    fn hypotheses(&self, slot: i64, now: &[Decode]) -> Vec<Prior> {
        let Some((_, same)) = self.past.iter().find(|(s, _)| *s == slot - 2) else {
            return Vec::new();
        };
        let other = self
            .past
            .iter()
            .find(|(s, _)| *s == slot - 1)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[]);
        let mut out = Vec::new();
        for h in same {
            // Already decoded at this frequency now?
            if now
                .iter()
                .any(|d| (d.freq_hz - h.f0).abs() < 4.0 && (d.start - h.start).abs() < 1200.0)
            {
                continue;
            }
            let mut messages = vec![h.bits77];
            if let Some((a, me, _)) = std_fields(h.bits77) {
                let reports = |to: u32, messages: &mut Vec<u128>| {
                    for g in [G_BLANK, G_RRR, G_RR73, G_RR73_GRID, G_73] {
                        messages.push(std_message(to, me, false, g));
                    }
                    for snr in -26..=15i32 {
                        let g = (32_400 + 35 + snr) as u32;
                        messages.push(std_message(to, me, false, g));
                        messages.push(std_message(to, me, true, g));
                    }
                };
                let my_grid = self.grids.get(&me).copied();
                if a > 2 {
                    // Mid-contact: the next step with the same partner.
                    reports(a, &mut messages);
                    if let Some(g) = my_grid {
                        messages.push(std_message(a, me, false, g));
                    }
                }
                if let Some(g) = my_grid {
                    messages.push(std_message(2, me, false, g));
                }
                // Anyone who called this station in between.
                for o in other {
                    if let Some((to, caller, _)) = std_fields(o.bits77) {
                        if to == me && caller != a {
                            reports(caller, &mut messages);
                        }
                    }
                }
            }
            messages.sort_unstable();
            messages.dedup();
            out.push(Prior {
                f0: h.f0,
                start: h.start,
                messages,
            });
        }
        out
    }
}

/// One decoded transmission.
#[derive(Debug, Clone, Serialize)]
pub struct Decode {
    #[serde(flatten)]
    pub message: Unpacked,
    /// The 77 message bits.
    #[serde(skip)]
    pub bits77: u128,
    /// Signal-to-noise ratio in a 2500 Hz bandwidth, dB.
    pub snr_db: f32,
    /// Start time relative to the nominal start, seconds.
    pub dt_s: f32,
    /// Audio frequency of the lowest tone, Hz.
    pub freq_hz: f32,
    /// Pass that found it (1 = before any subtraction).
    pub pass: u8,
    /// Channel bits corrected by the decoder.
    pub hard_errors: u32,
    /// Found by ordered-statistics decoding rather than belief propagation.
    pub osd: bool,
    /// Outside knowledge the decode leaned on.
    pub aid: Aid,
    /// Start of the first symbol, 12 kHz samples into the period.
    #[serde(skip)]
    pub start: f32,
    /// Decoder distance figures (diagnostics).
    #[serde(skip)]
    pub distance: f32,
    #[serde(skip)]
    pub margin: f32,
    #[serde(skip)]
    pub sync_ok: u8,
}

struct Hit {
    dec: Decoded,
    bits77: u128,
    f0: f32,
    /// Start of symbol 0, 12 kHz samples from the start of the period.
    start: f32,
    score: f32,
    aid: Aid,
    sync_ok: u8,
    /// Believed only when it names a station already heard.
    weak: bool,
}

/// Decoder for one protocol. Holds FFT plans; cheap to share.
pub struct SlotDecoder {
    pub protocol: Protocol,
    pub options: Options,
    n: usize,
    dec: usize,
    n2: usize,
    step: usize,
    nfft1: usize,
    fft_spec: Arc<dyn Fft<f32>>,
    fft_big: Arc<dyn Fft<f32>>,
    ifft_small: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Soft-bit group lengths, in symbols.
    groups: &'static [usize],
}

struct Spectrogram {
    /// Power, `frames` rows of `bins` values. Frame `t` is a symbol-long
    /// look starting at sample `(t - pad) * step`.
    p: Vec<f32>,
    bins: usize,
    frames: usize,
    pad: isize,
}

impl Spectrogram {
    #[inline]
    fn at(&self, t: isize, f: usize) -> f32 {
        let t = t + self.pad;
        if t < 0 || t as usize >= self.frames {
            0.0
        } else {
            self.p[t as usize * self.bins + f]
        }
    }
}

struct Candidate {
    /// Tone-0 frequency bin of the spectrogram (half tone spacing each).
    bin: usize,
    /// Start of symbol 0, in spectrogram steps.
    t: isize,
    score: f32,
}

impl SlotDecoder {
    pub fn new(protocol: Protocol, options: Options) -> Self {
        let n = protocol.period_samples();
        let nsps = protocol.nsps();
        let dec = nsps / SPS2;
        let n2 = n / dec;
        let nfft1 = 2 * nsps;
        let mut planner = FftPlanner::new();
        let window = (0..nfft1)
            .map(|i| 0.5 - 0.5 * (TAU * (i as f32 + 0.5) / nfft1 as f32).cos())
            .collect();
        Self {
            protocol,
            options,
            n,
            dec,
            n2,
            step: nsps / 4,
            nfft1,
            fft_spec: planner.plan_fft_forward(nfft1),
            fft_big: planner.plan_fft_forward(n),
            ifft_small: planner.plan_fft_inverse(n2),
            window,
            groups: match protocol {
                Protocol::Ft8 => &[1, 2, 3],
                Protocol::Ft4 => &[1, 2, 4],
            },
        }
    }

    /// Decode one period with no memory of earlier ones (beyond `hash`).
    pub fn decode(&self, audio: &[f32], hash: &mut CallHash) -> Vec<Decode> {
        let mut session = Session {
            hash: std::mem::take(hash),
            ..Session::default()
        };
        let out = self.decode_slot(audio, None, &mut session);
        *hash = session.hash;
        out
    }

    /// Decode one period. `audio` is 12 kHz real samples starting at the
    /// period boundary; shorter input is zero-padded, longer is cut.
    ///
    /// `slot` numbers the period (UTC time divided by the period length);
    /// with it, stations heard one and two periods ago are looked for again
    /// at their frequency with the handful of messages they are likely to
    /// send next. `None` turns that off.
    pub fn decode_slot(
        &self,
        audio: &[f32],
        slot: Option<i64>,
        session: &mut Session,
    ) -> Vec<Decode> {
        let mut buf = vec![0f32; self.n];
        let m = audio.len().min(self.n);
        buf[..m].copy_from_slice(&audio[..m]);
        let mut out: Vec<Decode> = Vec::new();
        let mut seen: HashSet<u128> = HashSet::new();
        let mut noise: Option<Vec<f32>> = None;
        let mut stale: Vec<(usize, isize)> = Vec::new();
        let scramble = self.protocol.scramble();
        let passes = self.options.max_passes;
        // The last round is the history search, on what the passes left.
        let mut pass = 0;
        loop {
            let history = pass == passes;
            let mut hits: Vec<Hit> = if history {
                let Some(slot) = slot else { break };
                if !self.options.history {
                    break;
                }
                let priors = session.hypotheses(slot, &out);
                if priors.is_empty() {
                    break;
                }
                let big = self.spectrum(&buf);
                priors
                    .par_iter()
                    .filter_map(|pr| self.try_prior(&big, pr, scramble))
                    .collect()
            } else {
                let spec = self.spectrogram(&buf);
                if noise.is_none() {
                    noise = Some(self.noise_floor(&spec));
                }
                let cands = self.candidates(&spec);
                if cands.is_empty() {
                    pass = passes;
                    continue;
                }
                let big = self.spectrum(&buf);
                // A candidate that failed before, with nothing subtracted
                // near it since, would see the same samples again.
                let fresh: Vec<&Candidate> = cands
                    .iter()
                    .filter(|c| {
                        !stale
                            .iter()
                            .any(|&(b, t)| b == c.bin && (t - c.t).abs() <= 1)
                    })
                    .collect();
                let tried: Vec<Option<Hit>> = fresh
                    .par_iter()
                    .map(|c| self.try_candidate(&big, c))
                    .collect();
                for (c, h) in fresh.iter().zip(&tried) {
                    if h.is_none() {
                        stale.push((c.bin, c.t));
                    }
                }
                tried.into_iter().flatten().collect()
            };
            hits.sort_by(|a, b| a.weak.cmp(&b.weak).then(b.score.total_cmp(&a.score)));
            let mut new = 0;
            for h in hits {
                if seen.contains(&h.bits77) {
                    continue;
                }
                let Some(msg) = message::unpack77(h.bits77 ^ scramble, &session.hash) else {
                    continue;
                };
                if h.weak && !believable(&msg, &h, session, scramble) {
                    continue;
                }
                seen.insert(h.bits77);
                let power = self.subtract(&mut buf, &h, !history);
                // Whatever failed within reach of this signal gets another
                // look now that it is gone.
                let reach = (self.protocol.ntones() as f64 + 4.0) * self.protocol.baud();
                let per_bin = SAMPLE_RATE / self.nfft1 as f64;
                stale.retain(|&(b, _)| (b as f64 * per_bin - h.f0 as f64).abs() > reach);
                let hash = &mut session.hash;
                for c in &msg.calls {
                    hash.insert(c);
                }
                // Re-unpack so a call learned in this same message shows.
                let msg = message::unpack77(h.bits77 ^ scramble, hash).unwrap_or(msg);
                let nz = noise.as_ref().unwrap();
                let bin = ((h.f0 as f64
                    + 0.5 * (self.protocol.ntones() - 1) as f64 * self.protocol.baud())
                    * self.nfft1 as f64
                    / SAMPLE_RATE)
                    .round() as usize;
                let sigma2 = nz[bin.min(nz.len() - 1)].max(1e-20);
                let snr = 10.0 * (power / (sigma2 * 2500.0 / 6000.0)).max(1e-9).log10();
                out.push(Decode {
                    message: msg,
                    bits77: h.bits77 ^ scramble,
                    snr_db: snr,
                    dt_s: h.start / SAMPLE_RATE as f32 - self.protocol.nominal_start_s() as f32,
                    freq_hz: h.f0,
                    pass: pass as u8 + 1,
                    hard_errors: h.dec.hard_errors,
                    osd: h.dec.osd,
                    aid: h.aid,
                    distance: h.dec.distance,
                    margin: h.dec.margin,
                    sync_ok: h.sync_ok,
                    start: h.start,
                });
                new += 1;
            }
            if history {
                break;
            }
            // Nothing new means nothing was subtracted: another pass would
            // see the same audio, so go straight to the history search.
            pass = if new == 0 { passes } else { pass + 1 };
        }
        if let Some(slot) = slot {
            session.remember(slot, &out);
        }
        out
    }

    /// Look for one earlier-heard station: align on its sync symbols near
    /// where it was, then score every message it might send now against
    /// the soft bits.
    fn try_prior(&self, big: &[C32], pr: &Prior, scramble: u128) -> Option<Hit> {
        let p = self.protocol;
        let nt = p.ntones();
        let f0 = pr.f0 as f64;
        let cb = self.baseband(big, f0);
        let ts0 = (pr.start / self.dec as f32).round() as isize;
        let fstep = p.baud() as f32 / 16.0;
        let mut best = (0f32, ts0, 0f32);
        for dt in -3..=3isize {
            for k in -4..=4 {
                let df = k as f32 * fstep;
                let s = self.sync_power(&cb, ts0 + dt, df);
                if s > best.0 {
                    best = (s, ts0 + dt, df);
                }
            }
        }
        let cs = self.symbol_spectra(&cb, best.1, best.2);
        let mut ok = 0;
        for (start, pat) in p.sync_blocks() {
            for (k, &tone) in pat.iter().enumerate() {
                let row = &cs[(start + k) * nt..(start + k + 1) * nt];
                let arg = (0..nt)
                    .max_by(|&a, &b| row[a].norm_sqr().total_cmp(&row[b].norm_sqr()))
                    .unwrap();
                ok += (arg == tone as usize) as usize;
            }
        }
        let sets = [
            self.soft_bits(&cs, 1, false),
            self.soft_bits(&cs, 2, false),
            self.soft_bits(&cs, 1, true),
        ];
        let norms: Vec<f32> = sets
            .iter()
            .map(|l| l.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9))
            .collect();
        // (z, bits, codeword, set)
        let mut top: Option<(f32, u128, [u8; ldpc::N], usize)> = None;
        let mut second = 0f32;
        for &bits in &pr.messages {
            let cw = ldpc::encode(ldpc::with_crc(bits ^ scramble));
            let mut z = 0f32;
            let mut which = 0;
            for (si, l) in sets.iter().enumerate() {
                let mut acc = 0f32;
                for i in 0..ldpc::N {
                    acc += if cw[i] == 1 { l[i] } else { -l[i] };
                }
                let zz = acc / norms[si];
                if zz > z {
                    z = zz;
                    which = si;
                }
            }
            match &top {
                Some(t) if z <= t.0 => second = second.max(z),
                _ => {
                    if let Some(t) = &top {
                        second = second.max(t.0);
                    }
                    top = Some((z, bits, cw, which));
                }
            }
        }
        let (z, bits, cw, which) = top?;
        // A weaker match is enough when the sync symbols also agree.
        let zmin = if ok >= 7 {
            self.options.history_z - 0.5
        } else {
            self.options.history_z
        };
        if z < zmin || z - second < 1.0 {
            return None;
        }
        let l = &sets[which];
        let hard = (0..ldpc::N)
            .filter(|&i| (l[i] > 0.0) as u8 != cw[i])
            .count() as u32;
        Some(Hit {
            dec: Decoded {
                word91: ldpc::with_crc(bits ^ scramble),
                codeword: cw,
                hard_errors: hard,
                distance: z,
                osd: false,
                margin: z - second,
            },
            bits77: bits ^ scramble,
            f0: pr.f0 + best.2,
            start: (best.1 * self.dec as isize) as f32,
            score: best.0,
            aid: Aid::History,
            sync_ok: ok as u8,
            weak: false,
        })
    }

    fn spectrogram(&self, buf: &[f32]) -> Spectrogram {
        let nsps = self.protocol.nsps();
        let bins = ((self.options.fmax_hz as f64
            + (self.protocol.ntones() + 2) as f64 * self.protocol.baud())
            * self.nfft1 as f64
            / SAMPLE_RATE) as usize
            + 2;
        let bins = bins.min(self.nfft1 / 2);
        // Frames start 2.2 s (FT8) before the period so early signals keep
        // their later sync blocks.
        let pad = (2.7 * SAMPLE_RATE / self.step as f64 * self.protocol.period_s() / 15.0) as isize;
        let frames = (self.n / self.step) + pad as usize;
        let mut p = vec![0f32; frames * bins];
        let half = (nsps / 2) as isize;
        p.par_chunks_mut(bins).enumerate().for_each_init(
            || {
                (
                    vec![C32::default(); self.nfft1],
                    vec![C32::default(); self.fft_spec.get_inplace_scratch_len()],
                )
            },
            |(x, scratch), (t, row)| {
                let s0 = (t as isize - pad) * self.step as isize - half;
                for (i, v) in x.iter_mut().enumerate() {
                    let k = s0 + i as isize;
                    *v = if k >= 0 && (k as usize) < buf.len() {
                        C32::new(buf[k as usize] * self.window[i], 0.0)
                    } else {
                        C32::default()
                    };
                }
                self.fft_spec.process_with_scratch(x, scratch);
                for (o, v) in row.iter_mut().zip(x.iter()) {
                    *o = v.norm_sqr();
                }
            },
        );
        Spectrogram {
            p,
            bins,
            frames,
            pad,
        }
    }

    /// Per-bin estimate of the noise variance per sample (white-noise
    /// equivalent), from the time median of each bin smoothed over frequency.
    fn noise_floor(&self, spec: &Spectrogram) -> Vec<f32> {
        let wsum: f32 = self.window.iter().map(|w| w * w).sum();
        let lo = spec.pad as usize;
        let rows = spec.frames - lo;
        let mut med = vec![0f32; spec.bins];
        let mut col = vec![0f32; rows];
        for f in 0..spec.bins {
            for (t, c) in col.iter_mut().enumerate() {
                *c = spec.p[(t + lo) * spec.bins + f];
            }
            let k = rows / 2;
            col.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
            med[f] = col[k] / (wsum * std::f32::consts::LN_2);
        }
        let w = 16usize;
        (0..spec.bins)
            .map(|f| {
                let a = f.saturating_sub(w);
                let b = (f + w + 1).min(spec.bins);
                let mut v = med[a..b].to_vec();
                let k = v.len() * 3 / 10;
                v.select_nth_unstable_by(k, |x, y| x.total_cmp(y));
                v[k]
            })
            .collect()
    }

    fn candidates(&self, spec: &Spectrogram) -> Vec<Candidate> {
        let p = self.protocol;
        let nt = p.ntones();
        let blocks = p.sync_blocks();
        let hz_per_bin = SAMPLE_RATE / self.nfft1 as f64;
        let b0 = ((self.options.fmin_hz as f64 / hz_per_bin).ceil() as usize).max(1);
        let b1 = ((self.options.fmax_hz as f64 / hz_per_bin) as usize)
            .min(spec.bins.saturating_sub(2 * nt + 1));
        if b1 <= b0 {
            return Vec::new();
        }
        let steps_per_s = SAMPLE_RATE / self.step as f64;
        let nominal = (p.nominal_start_s() * steps_per_s).round() as isize;
        let (early, late) = match p {
            Protocol::Ft8 => (2.5, 3.0),
            Protocol::Ft4 => (1.0, 1.6),
        };
        let t0 = nominal - (early * steps_per_s) as isize;
        let t1 = nominal + (late * steps_per_s) as isize;
        // For every bin, its two best start times (well apart).
        let best: Vec<[(f32, isize); 2]> = (b0..=b1)
            .into_par_iter()
            .map(|bin| {
                let mut scores: Vec<f32> = Vec::with_capacity((t1 - t0 + 1) as usize);
                for t in t0..=t1 {
                    let mut sig = [0f32; 4];
                    let mut tot = [0f32; 4];
                    for (bi, (start, pat)) in blocks.iter().enumerate() {
                        for (k, &c) in pat.iter().enumerate() {
                            let tt = t + 4 * (start + k) as isize;
                            sig[bi] += spec.at(tt, bin + 2 * c as usize);
                            for tone in 0..nt {
                                tot[bi] += spec.at(tt, bin + 2 * tone);
                            }
                        }
                    }
                    let ratio = |s: f32, t: f32| {
                        if t > s && s > 0.0 {
                            s * (nt - 1) as f32 / (t - s)
                        } else {
                            0.0
                        }
                    };
                    let nb = blocks.len();
                    let all = ratio(sig[..nb].iter().sum(), tot[..nb].iter().sum());
                    let head = ratio(sig[..nb - 1].iter().sum(), tot[..nb - 1].iter().sum());
                    let tail = ratio(sig[1..nb].iter().sum(), tot[1..nb].iter().sum());
                    scores.push(all.max(head).max(tail));
                }
                let mut top = [(0f32, 0isize); 2];
                for (i, &s) in scores.iter().enumerate() {
                    if s > top[0].0 {
                        top[0] = (s, t0 + i as isize);
                    }
                }
                for (i, &s) in scores.iter().enumerate() {
                    let t = t0 + i as isize;
                    if (t - top[0].1).abs() > 4 && s > top[1].0 {
                        top[1] = (s, t);
                    }
                }
                top
            })
            .collect();
        let mut sorted: Vec<f32> = best.iter().map(|b| b[0].0).collect();
        let k = sorted.len() * 4 / 10;
        sorted.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        let base = sorted[k].max(1e-12);
        let mut out: Vec<Candidate> = Vec::new();
        for (i, tops) in best.iter().enumerate() {
            for &(s, t) in tops {
                let rel = s / base;
                if rel < self.options.sync_min {
                    continue;
                }
                // Drop it when a neighbouring bin has the same start time
                // with a better score (the same signal seen off-centre).
                let beaten = [i.wrapping_sub(1), i + 1].iter().any(|&j| {
                    j < best.len()
                        && best[j]
                            .iter()
                            .any(|&(s2, t2)| (t2 - t).abs() <= 1 && s2 > s)
                });
                if !beaten {
                    out.push(Candidate {
                        bin: b0 + i,
                        t,
                        score: rel,
                    });
                }
            }
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out.truncate(self.options.max_candidates);
        out
    }

    fn spectrum(&self, buf: &[f32]) -> Vec<C32> {
        let mut x: Vec<C32> = buf.iter().map(|&v| C32::new(v, 0.0)).collect();
        self.fft_big.process(&mut x);
        x.truncate(self.n / 2 + 1);
        x
    }

    /// Complex baseband around a candidate: tone 0 at 0 Hz, 32 samples per
    /// symbol, the whole period.
    fn baseband(&self, big: &[C32], f0: f64) -> Vec<C32> {
        let df = SAMPLE_RATE / self.n as f64;
        let baud = self.protocol.baud();
        let i0 = (f0 / df).round() as isize;
        let lo = (-1.5 * baud / df).round() as isize;
        let hi = (((self.protocol.ntones() - 1) as f64 + 1.5) * baud / df).round() as isize;
        let taper = (0.5 * baud / df) as isize;
        let mut x = vec![C32::default(); self.n2];
        for k in lo..=hi {
            let src = i0 + k;
            if src < 1 || src as usize >= big.len() {
                continue;
            }
            let w = if k - lo < taper {
                0.5 - 0.5 * (std::f32::consts::PI * (k - lo) as f32 / taper as f32).cos()
            } else if hi - k < taper {
                0.5 - 0.5 * (std::f32::consts::PI * (hi - k) as f32 / taper as f32).cos()
            } else {
                1.0
            };
            let dst = k.rem_euclid(self.n2 as isize) as usize;
            x[dst] = big[src as usize] * w;
        }
        self.ifft_small.process(&mut x);
        x
    }

    /// Sync power at baseband sample offset `ts` and frequency offset `df`.
    fn sync_power(&self, cb: &[C32], ts: isize, df_hz: f32) -> f32 {
        let fs2 = SAMPLE_RATE as f32 / self.dec as f32;
        let wstep = -TAU * df_hz / fs2;
        let mut total = 0f32;
        for (start, pat) in self.protocol.sync_blocks() {
            for (k, &c) in pat.iter().enumerate() {
                let s = ts + ((start + k) * SPS2) as isize;
                if s < 0 || (s as usize + SPS2) > cb.len() {
                    continue;
                }
                let w = wstep - TAU * c as f32 / SPS2 as f32;
                let rot = C32::from_polar(1.0, w);
                let mut ph = C32::new(1.0, 0.0);
                let mut acc = C32::default();
                for v in &cb[s as usize..s as usize + SPS2] {
                    acc += v * ph;
                    ph *= rot;
                }
                total += acc.norm_sqr();
            }
        }
        total
    }

    /// Complex amplitude of every tone in every symbol.
    fn symbol_spectra(&self, cb: &[C32], ts: isize, df_hz: f32) -> Vec<C32> {
        let nt = self.protocol.ntones();
        let nsym = self.protocol.nsym();
        let fs2 = SAMPLE_RATE as f32 / self.dec as f32;
        let wstep = -TAU * df_hz / fs2;
        let mut cs = vec![C32::default(); nsym * nt];
        let mut tmp = [C32::default(); SPS2];
        for k in 0..nsym {
            let s = ts + (k * SPS2) as isize;
            if s < 0 || (s as usize + SPS2) > cb.len() {
                continue;
            }
            // Remove the frequency offset (phase continuous across symbols).
            let rot = C32::from_polar(1.0, wstep);
            let mut ph = C32::from_polar(1.0, wstep * (k * SPS2) as f32);
            for (t, v) in tmp.iter_mut().zip(&cb[s as usize..s as usize + SPS2]) {
                *t = v * ph;
                ph *= rot;
            }
            for tone in 0..nt {
                let rot = C32::from_polar(1.0, -TAU * tone as f32 / SPS2 as f32);
                let mut ph = C32::new(1.0, 0.0);
                let mut acc = C32::default();
                for v in &tmp {
                    acc += v * ph;
                    ph *= rot;
                }
                cs[k * nt + tone] = acc;
            }
        }
        cs
    }

    /// Soft bits (positive = 1) from joint detection over `len` symbols.
    fn soft_bits(&self, cs: &[C32], len: usize, ratio: bool) -> [f32; ldpc::N] {
        let p = self.protocol;
        let nt = p.ntones();
        let bps = p.bits_per_symbol();
        let gray = p.gray();
        let mut out = [0f32; ldpc::N];
        let mut bit0 = 0;
        let mut mags = vec![0f32; 1 << (bps * len)];
        for &(start, count) in p.data_blocks() {
            let mut k = 0;
            while k < count {
                let g = len.min(count - k);
                let nb = bps * g;
                let combos = 1usize << nb;
                for (i, m) in mags.iter_mut().enumerate().take(combos) {
                    let mut acc = C32::default();
                    for s in 0..g {
                        let v = (i >> (bps * (g - 1 - s))) & (nt - 1);
                        acc += cs[(start + k + s) * nt + gray[v] as usize];
                    }
                    *m = acc.norm();
                }
                for b in 0..nb {
                    let mask = 1usize << (nb - 1 - b);
                    let mut m1 = 0f32;
                    let mut m0 = 0f32;
                    for (i, &m) in mags.iter().enumerate().take(combos) {
                        if i & mask != 0 {
                            m1 = m1.max(m);
                        } else {
                            m0 = m0.max(m);
                        }
                    }
                    out[bit0 + b] = if ratio {
                        (m1 - m0) / m1.max(m0).max(1e-20)
                    } else {
                        m1 - m0
                    };
                }
                bit0 += nb;
                k += g;
            }
        }
        // Unit variance, then the scale belief propagation works best at.
        let mean = out.iter().sum::<f32>() / ldpc::N as f32;
        let var = out.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / ldpc::N as f32;
        let k = 2.83 / var.sqrt().max(1e-12);
        for v in &mut out {
            *v *= k;
        }
        out
    }

    fn try_candidate(&self, big: &[C32], c: &Candidate) -> Option<Hit> {
        let p = self.protocol;
        let nt = p.ntones();
        let f0 = c.bin as f64 * SAMPLE_RATE / self.nfft1 as f64;
        let cb = self.baseband(big, f0);
        // Fine time, then frequency, then time again.
        let ts0 = c.t * (self.step / self.dec) as isize;
        let span = (self.step / self.dec) as isize + 2;
        let fstep = p.baud() as f32 / 16.0;
        let mut best_t = ts0;
        let mut best = 0f32;
        for dt in -span..=span {
            let s = self.sync_power(&cb, ts0 + dt, 0.0);
            if s > best {
                best = s;
                best_t = ts0 + dt;
            }
        }
        let mut best_f = 0f32;
        let mut curve = [0f32; 13];
        for (i, v) in curve.iter_mut().enumerate() {
            let df = (i as f32 - 6.0) * fstep;
            *v = self.sync_power(&cb, best_t, df);
            if *v > best {
                best = *v;
                best_f = df;
            }
        }
        // Parabolic refinement of the frequency peak.
        let i = ((best_f / fstep).round() as isize + 6) as usize;
        if i > 0 && i < 12 {
            let (a, b, cc) = (curve[i - 1], curve[i], curve[i + 1]);
            let d = a - 2.0 * b + cc;
            if d < 0.0 {
                best_f += 0.5 * (a - cc) / d * fstep;
            }
        }
        for dt in -4..=4isize {
            let s = self.sync_power(&cb, best_t + dt, best_f);
            if s > best {
                best = s;
                best_t += dt;
            }
        }
        let cs = self.symbol_spectra(&cb, best_t, best_f);
        // Hard sync check.
        let mut ok = 0;
        for (start, pat) in p.sync_blocks() {
            for (k, &tone) in pat.iter().enumerate() {
                let row = &cs[(start + k) * nt..(start + k + 1) * nt];
                let (arg, _) = row.iter().enumerate().fold((0, 0f32), |m, (i, v)| {
                    if v.norm_sqr() > m.1 {
                        (i, v.norm_sqr())
                    } else {
                        m
                    }
                });
                ok += (arg == tone as usize) as usize;
            }
        }
        let need = match p {
            Protocol::Ft8 => 6,
            Protocol::Ft4 => 7,
        };
        if ok < need {
            return None;
        }
        let hit = |dec: Decoded, ap: bool, weak: bool| -> Option<Hit> {
            let aid = if ap { Aid::Cq } else { Aid::None };
            let bits77 = dec.word91 >> 14;
            if bits77 == 0 {
                return None;
            }
            Some(Hit {
                dec,
                bits77,
                f0: f0 as f32 + best_f,
                start: (best_t * self.dec as isize) as f32,
                score: best,
                aid,
                sync_ok: ok as u8,
                weak,
            })
        };
        let mut sets: Vec<[f32; ldpc::N]> = Vec::with_capacity(4);
        for &g in self.groups {
            sets.push(self.soft_bits(&cs, g, false));
        }
        for &g in self.groups {
            sets.push(self.soft_bits(&cs, g, true));
        }
        let mut snaps: Vec<Vec<[f32; ldpc::N]>> = Vec::with_capacity(sets.len());
        for llr in &sets {
            let mut sn = Vec::with_capacity(3);
            if let Some(d) = ldpc::bp_decode_snap(llr, 30, Some(&mut sn)) {
                return hit(d, false, false);
            }
            snaps.push(sn);
        }
        // Two stations on one frequency a fraction of a symbol apart share
        // one sync peak between them: try either side of it.
        if ok >= 10 {
            for shift in [8isize, -8, 16, -16] {
                let cs2 = self.symbol_spectra(&cb, best_t + shift, best_f);
                for (g, ratio) in [
                    (1, false),
                    (self.groups[2], false),
                    (1, true),
                    (self.groups[1], false),
                ] {
                    let llr = self.soft_bits(&cs2, g, ratio);
                    if let Some(dec) = ldpc::bp_decode(&llr, 30) {
                        let bits77 = dec.word91 >> 14;
                        if bits77 == 0 {
                            continue;
                        }
                        return Some(Hit {
                            dec,
                            bits77,
                            f0: f0 as f32 + best_f,
                            start: ((best_t + shift) * self.dec as isize) as f32,
                            score: best,
                            aid: Aid::None,
                            sync_ok: ok as u8,
                            weak: false,
                        });
                    }
                }
            }
        }
        // Two strong stations on one frequency with the same timing: which
        // one is on top changes as they fade. Try each stretch both ways.
        if ok * 4 >= p.sync_blocks().iter().map(|(_, b)| b.len()).sum::<usize>() * 3 {
            if let Some(d) = self.try_shared(&cs) {
                return hit(d, false, false);
            }
        }
        // A-priori CQ: the first 29 bits (CQ, no suffix) and the type.
        let ap_bits: u128 = (2u128 << 49 | 1) ^ p.scramble();
        let ap_mask: u128 = ((1u128 << 29) - 1) << 48 | 7;
        let ap_sets: Vec<[f32; ldpc::N]> = if self.options.ap_cq {
            sets.iter()
                .take(3)
                .map(|llr| {
                    let mut l = *llr;
                    let big = l.iter().fold(0f32, |m, v| m.max(v.abs())) * 1.01;
                    for (i, v) in l.iter_mut().enumerate().take(77) {
                        if (ap_mask >> (76 - i)) & 1 != 0 {
                            *v = if (ap_bits >> (76 - i)) & 1 != 0 {
                                big
                            } else {
                                -big
                            };
                        }
                    }
                    l
                })
                .collect()
        } else {
            Vec::new()
        };
        for llr in &ap_sets {
            if let Some(d) = ldpc::bp_decode(llr, 30) {
                if d.hard_errors <= 40 {
                    return hit(d, true, false);
                }
            }
        }
        if self.options.osd_order == 0 {
            return None;
        }
        if ok < need + 2 {
            return None;
        }
        let mut weak: Option<Decoded> = None;
        for &si in [0usize, 3, 1, 4, 2, 5].iter().take(self.options.osd_sets) {
            let mut inputs: Vec<&[f32; ldpc::N]> = vec![&sets[si]];
            inputs.extend(snaps[si].iter().take(self.options.osd_snapshots));
            for llr in inputs {
                let mut d = ldpc::osd_decode(llr, self.options.osd_order, 20);
                // Judge the codeword against the channel values, not the
                // posteriors it was found from.
                let (hard, dist) = ldpc::distance_to(&sets[si], &d.codeword);
                d.hard_errors = hard;
                d.distance = dist;
                match osd_grade(&d, ok) {
                    2 => return hit(d, false, false),
                    _ if weak.as_ref().is_none_or(|w| d.margin > w.margin) => weak = Some(d),
                    _ => {}
                }
            }
        }
        // With the CQ bits pinned the code has far fewer words to
        // confuse, so a smaller winning margin is enough.
        let mut weak_ap: Option<Decoded> = None;
        for (ai, llr) in ap_sets.iter().enumerate() {
            let mut d = ldpc::osd_decode(llr, self.options.osd_order, 20);
            let (hard, dist) = ldpc::distance_to(&sets[ai], &d.codeword);
            d.hard_errors = hard;
            d.distance = dist;
            // The second call's suffix flag is free: a set flag is noise.
            let suffix = (d.word91 >> (14 + 19)) & 1 != 0;
            let sure =
                (d.margin >= 1.5 && hard <= 45) || (d.margin >= 1.3 && hard <= 36 && ok >= 11);
            if sure && !suffix && ok >= 9 {
                return hit(d, true, false);
            }
            if !suffix && d.margin >= 1.1 && weak_ap.as_ref().is_none_or(|w| d.margin > w.margin) {
                weak_ap = Some(d);
            }
        }
        if let Some(w) = &weak {
            if weak_ap.as_ref().is_some_and(|a| a.margin > w.margin) {
                return hit(weak_ap.unwrap(), true, true);
            }
        } else if let Some(a) = weak_ap {
            return hit(a, true, true);
        }
        if let Some(d) = weak {
            return hit(d, false, true);
        }
        None
    }

    /// Decode one of two signals sharing a frequency and timing. In each
    /// symbol the two strongest tones are taken to be the two signals;
    /// which is which changes as they fade. Where the two are of similar
    /// strength only the bits they agree on are used. The stretches between
    /// are tried both ways round. A result counts only if nearly every
    /// symbol it implies is one of the two strongest.
    fn try_shared(&self, cs: &[C32]) -> Option<Decoded> {
        const MAX_STRETCHES: usize = 9;
        const SECOND_MIN: f32 = 0.5;
        // A second tone must stand this far above the third to count as a signal.
        const RATIO: f32 = 1.0;
        let p = self.protocol;
        let nt = p.ntones();
        let bps = p.bits_per_symbol();
        let nsym = cs.len() / nt;
        let mut rest = cs.to_vec();
        let mut first = vec![0u8; nsym];
        let mut second = vec![0u8; nsym];
        let mut close = vec![false; nsym];
        let mut trust = vec![0f32; nsym];
        let argmax = |row: &[C32]| {
            row.iter().enumerate().fold((0, -1f32), |m, (i, v)| {
                if v.norm_sqr() > m.1 {
                    (i, v.norm_sqr())
                } else {
                    m
                }
            })
        };
        for sym in 0..nsym {
            let row = &mut rest[sym * nt..(sym + 1) * nt];
            let (a, pa) = argmax(row);
            row[a] = C32::default();
            let (b, pb) = argmax(row);
            first[sym] = a as u8;
            second[sym] = b as u8;
            close[sym] = pa < 2.56 * pb;
            let (_, pc) = {
                let mut r2 = row.to_vec();
                r2[b] = C32::default();
                argmax(&r2)
            };
            trust[sym] = ((pb / pc.max(1e-20)).sqrt() - 1.0).clamp(0.0, RATIO) / RATIO;
        }
        let top = self.soft_bits(cs, 1, false);
        let under = self.soft_bits(&rest, 1, false);
        // Data symbols in bit order, and the stretch each belongs to.
        let order: Vec<usize> = p
            .data_blocks()
            .iter()
            .flat_map(|&(start, count)| start..start + count)
            .collect();
        let mut stretch = vec![usize::MAX; order.len()];
        let mut runs: Vec<usize> = Vec::new();
        let mut open = false;
        for (d, &sym) in order.iter().enumerate() {
            if close[sym] {
                open = false;
                continue;
            }
            if !open {
                runs.push(0);
                open = true;
            }
            stretch[d] = runs.len() - 1;
            *runs.last_mut().unwrap() += 1;
        }
        // Too many stretches to try every way: fold the shortest into the
        // one before it.
        while runs.len() > MAX_STRETCHES {
            let k = (1..runs.len()).min_by_key(|&k| runs[k]).unwrap();
            runs[k - 1] += runs[k];
            runs.remove(k);
            for v in stretch.iter_mut() {
                if *v != usize::MAX && *v >= k {
                    *v -= 1;
                }
            }
        }
        // No second signal: nothing here for this method.
        let second_there = trust.iter().sum::<f32>() / nsym as f32;
        if runs.len() < 2 || second_there < SECOND_MIN {
            return None;
        }
        let build = |mask: usize| {
            let mut llr = top;
            for (i, v) in llr.iter_mut().enumerate() {
                let st = stretch[i / bps];
                if st == usize::MAX {
                    if (*v > 0.0) != (under[i] > 0.0) {
                        *v = 0.0;
                    }
                } else if (mask >> st) & 1 != 0 {
                    *v = under[i] * trust[order[i / bps]];
                }
            }
            llr
        };
        let fits = |d: &Decoded| {
            let tones = p.tones_of_codeword(&d.codeword);
            let fit = tones
                .iter()
                .enumerate()
                .filter(|&(k, &t)| t == first[k] || t == second[k])
                .count();
            fit * 10 >= nsym * 9 && d.word91 >> 14 != 0
        };
        for mask in 1usize..(1 << runs.len()) {
            if let Some(d) = ldpc::bp_decode(&build(mask), 30) {
                if fits(&d) {
                    return Some(d);
                }
            }
        }
        // With this many bits left open belief propagation often stalls
        // where ordered statistics does not. The best margin over all the
        // ways round wins, if it is a clear one.
        let mut best: Option<Decoded> = None;
        for mask in 1usize..(1 << runs.len()) {
            let d = ldpc::osd_decode(&build(mask), 2, 20);
            if ldpc::crc_ok(d.word91)
                && fits(&d)
                && best.as_ref().is_none_or(|b| d.margin > b.margin)
            {
                best = Some(d);
            }
        }
        best.filter(|d| d.margin >= 3.0)
    }

    /// Rebuild the decoded signal and take it out of `buf`. Returns the
    /// signal's mean power.
    fn subtract(&self, buf: &mut [f32], h: &Hit, apply: bool) -> f32 {
        let p = self.protocol;
        let nsps = p.nsps();
        let mut tones = p.tones_of_codeword(&h.dec.codeword);
        let mut start = h.start.round() as isize;
        if p == Protocol::Ft4 {
            tones.insert(0, 0);
            tones.push(0);
            start -= nsps as isize;
        }
        let cref = gfsk(&tones, h.f0 as f64, p.baud(), p.bt(), nsps, SAMPLE_RATE);
        const BLK: usize = 48;
        let nblk = cref.len() / BLK;
        let mut zb = vec![C32::default(); nblk];
        let mut valid = vec![0f32; nblk];
        for (b, (z, v)) in zb.iter_mut().zip(valid.iter_mut()).enumerate() {
            let mut acc = C32::default();
            let mut cnt = 0;
            for i in b * BLK..(b + 1) * BLK {
                let k = start + i as isize;
                if k >= 0 && (k as usize) < buf.len() {
                    acc += cref[i].conj() * buf[k as usize];
                    cnt += 1;
                }
            }
            if cnt == BLK {
                *z = acc / BLK as f32;
                *v = 1.0;
            }
        }
        // Smooth with a raised-cosine window about two symbols long.
        let half = (match p {
            Protocol::Ft8 => 2000,
            Protocol::Ft4 => 700,
        } / BLK) as isize;
        let win: Vec<f32> = (-half..=half)
            .map(|i| {
                (0.5 * std::f32::consts::PI * i as f32 / (half + 1) as f32)
                    .cos()
                    .powi(2)
            })
            .collect();
        let mut env = vec![C32::default(); nblk];
        for (b, e) in env.iter_mut().enumerate() {
            let mut acc = C32::default();
            let mut wsum = 0f32;
            for (j, &w) in win.iter().enumerate() {
                let q = b as isize + j as isize - half;
                if q >= 0 && (q as usize) < nblk && valid[q as usize] > 0.0 {
                    acc += zb[q as usize] * w;
                    wsum += w;
                }
            }
            if wsum > 0.0 {
                *e = acc / wsum;
            }
        }
        let mut power = 0f64;
        let mut cnt = 0usize;
        // Ramp symbols of FT4 are outside the power estimate.
        let (pa, pb) = if p == Protocol::Ft4 {
            (nsps, cref.len() - nsps)
        } else {
            (0, cref.len())
        };
        for i in 0..cref.len() {
            let k = start + i as isize;
            if k < 0 || k as usize >= buf.len() {
                continue;
            }
            // Linear interpolation between block centres.
            let x = (i as f32 - (BLK as f32 - 1.0) / 2.0) / BLK as f32;
            let b0 = x.floor().clamp(0.0, (nblk - 1) as f32) as usize;
            let b1 = (b0 + 1).min(nblk - 1);
            let fr = (x - b0 as f32).clamp(0.0, 1.0);
            let a = env[b0] * (1.0 - fr) + env[b1] * fr;
            if i >= pa && i < pb {
                power += 2.0 * a.norm_sqr() as f64;
                cnt += 1;
            }
            if apply {
                buf[k as usize] -= 2.0 * (a * cref[i]).re;
            }
        }
        (power / cnt.max(1) as f64) as f32
    }
}

/// Ordered-statistics results carry no independent check, so only close
/// matches are believed.
/// Should an ordered-statistics result with no clear winner margin be
/// believed? Random bits rarely name a station already heard, call CQ, or
/// even form an everyday message between two well-formed callsigns, so
/// those earn progressively lower bars.
fn believable(msg: &Unpacked, h: &Hit, session: &Session, scramble: u128) -> bool {
    let hash = &session.hash;
    let known = msg.calls.iter().filter(|c| hash.knows(c)).count();
    let plain = msg.kind == "1" && !msg.text.contains("/R") && !msg.text.contains(" R ");
    // A grid that contradicts the one this station sent before is a sign
    // of a near-miss codeword.
    if let Some((_, from, g)) = std_fields(h.bits77 ^ scramble) {
        if g <= 32_400 && g != G_RR73_GRID && session.grids.get(&from).is_some_and(|&old| old != g)
        {
            return false;
        }
    }
    let m = h.dec.margin;
    if msg.calls.len() >= 2 && known >= 2 {
        m >= 1.1
    } else if plain && msg.calls.len() == 1 && known == 1 && msg.text.starts_with("CQ ") {
        m >= 1.1
    } else if plain && known == 1 && msg.calls.len() == 2 {
        m >= 1.3 && h.sync_ok >= 10
    } else {
        false
    }
}

fn osd_grade(d: &Decoded, sync_ok: usize) -> u8 {
    if d.margin >= 2.0 && sync_ok >= 10 {
        2
    } else if d.margin >= 1.2 {
        1
    } else {
        0
    }
}
