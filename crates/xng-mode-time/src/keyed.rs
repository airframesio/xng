//! Second-synchronous pulse decoder shared by every keyed time station.
//!
//! Each station marks every second by keying one signal component (see
//! [`crate::front::Source`]) for a time that codes that second's symbol:
//! WWVB drops its carrier for 0.2/0.5/0.8 s, DCF77 for 0.1/0.2 s, MSF for one
//! to five 100 ms slots, JJY raises it for 0.8/0.5/0.2 s, WWV/WWVH send a
//! 100 Hz burst of 0.2/0.5/0.8 s, BPM and CHU a 1 kHz tick, RWM a carrier
//! pulse. A [`Layout`] lists a station's symbols as keyed intervals measured
//! from the true top of the second.
//!
//! A [`Chain`] runs one layout on one envelope:
//!
//! 1. **Second sync.** The envelope is folded modulo one second (an
//!    exponentially weighted average per millisecond bin). Every second
//!    starts with the same edge, so the fold shows it even when single
//!    seconds are buried in noise; its position gives the second phase to a
//!    fraction of a millisecond.
//! 2. **Symbol slicing.** Each whole second is matched against every symbol
//!    template (least squares against the tracked keyed / unkeyed levels).
//!    The best fit is the symbol; the ratio to the runner-up is its
//!    confidence and the residual gives the keying SNR.
//! 3. **Framing.** The last 60 symbols are handed to the station's frame
//!    parser ([`crate::stations`]) once per second.

use crate::front::{Source, ENV_RATE};
use std::collections::VecDeque;

/// One symbol of a station's alphabet.
#[derive(Debug, Clone, Copy)]
pub struct SymDef {
    pub code: u8,
    /// Keyed intervals, seconds from the true top of the second.
    pub keyed: &'static [(f32, f32)],
    /// How often the symbol is sent (relative), for the sync pattern.
    pub w: f32,
}

/// A station's keying layout.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// Station family this layout belongs to (for labels and framing).
    pub family: Family,
    pub source: Source,
    /// True when "keyed" is the higher envelope level (a pulse is sent);
    /// false when keying reduces the carrier (WWVB, DCF77, MSF).
    pub keyed_high: bool,
    pub symbols: &'static [SymDef],
}

/// The station families with a keyed layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Wwv,
    Wwvb,
    Dcf77,
    Msf,
    Jjy,
    Bpm,
    Rwm,
    ChuTicks,
}

// Symbol codes. Each family uses its own subset.
pub const ZERO: u8 = 0;
pub const ONE: u8 = 1;
pub const MARK: u8 = 2;
pub const HOLE: u8 = 3;
// MSF: A and B bits; code = A + 2·B for data seconds, MSF_M for the minute.
pub const MSF_M: u8 = 4;
// Tick stations.
pub const T_SHORT: u8 = 0;
pub const T_LONG: u8 = 1;
pub const T_MINUTE: u8 = 2;
pub const T_NONE: u8 = 3;
pub const T_OTHER: u8 = 4;
pub const T_HOUR: u8 = 5;

pub const WWVB: Layout = Layout {
    family: Family::Wwvb,
    source: Source::Carrier,
    keyed_high: false,
    symbols: &[
        SymDef {
            code: ZERO,
            keyed: &[(0.0, 0.2)],
            w: 0.55,
        },
        SymDef {
            code: ONE,
            keyed: &[(0.0, 0.5)],
            w: 0.33,
        },
        SymDef {
            code: MARK,
            keyed: &[(0.0, 0.8)],
            w: 0.12,
        },
    ],
};

pub const DCF77: Layout = Layout {
    family: Family::Dcf77,
    source: Source::Carrier,
    keyed_high: false,
    symbols: &[
        SymDef {
            code: ZERO,
            keyed: &[(0.0, 0.1)],
            w: 0.6,
        },
        SymDef {
            code: ONE,
            keyed: &[(0.0, 0.2)],
            w: 0.38,
        },
        // Second 59: no reduction (the minute mark is the missing pulse).
        SymDef {
            code: MARK,
            keyed: &[],
            w: 0.02,
        },
    ],
};

pub const MSF: Layout = Layout {
    family: Family::Msf,
    source: Source::Carrier,
    keyed_high: false,
    symbols: &[
        SymDef {
            code: 0,
            keyed: &[(0.0, 0.1)],
            w: 0.5,
        },
        SymDef {
            code: 1,
            keyed: &[(0.0, 0.2)],
            w: 0.3,
        },
        SymDef {
            code: 2,
            keyed: &[(0.0, 0.1), (0.2, 0.3)],
            w: 0.1,
        },
        SymDef {
            code: 3,
            keyed: &[(0.0, 0.3)],
            w: 0.08,
        },
        SymDef {
            code: MSF_M,
            keyed: &[(0.0, 0.5)],
            w: 0.02,
        },
    ],
};

pub const JJY: Layout = Layout {
    family: Family::Jjy,
    source: Source::Carrier,
    keyed_high: true,
    symbols: &[
        SymDef {
            code: ZERO,
            keyed: &[(0.0, 0.8)],
            w: 0.55,
        },
        SymDef {
            code: ONE,
            keyed: &[(0.0, 0.5)],
            w: 0.33,
        },
        SymDef {
            code: MARK,
            keyed: &[(0.0, 0.2)],
            w: 0.12,
        },
    ],
};

pub const WWV: Layout = Layout {
    family: Family::Wwv,
    source: Source::Sub100,
    keyed_high: true,
    symbols: &[
        SymDef {
            code: ZERO,
            keyed: &[(0.03, 0.2)],
            w: 0.55,
        },
        SymDef {
            code: ONE,
            keyed: &[(0.03, 0.5)],
            w: 0.33,
        },
        SymDef {
            code: MARK,
            keyed: &[(0.03, 0.8)],
            w: 0.1,
        },
        SymDef {
            code: HOLE,
            keyed: &[],
            w: 0.02,
        },
    ],
};

pub const BPM: Layout = Layout {
    family: Family::Bpm,
    source: Source::Tick1000,
    keyed_high: true,
    symbols: &[
        SymDef {
            code: T_SHORT,
            keyed: &[(0.0, 0.01)],
            w: 0.9,
        },
        SymDef {
            code: T_LONG,
            keyed: &[(0.0, 0.1)],
            w: 0.05,
        },
        SymDef {
            code: T_MINUTE,
            keyed: &[(0.0, 0.3)],
            w: 0.02,
        },
        // An 800 ms minute tone is WWV's, not BPM's: keep it out of T_MINUTE.
        SymDef {
            code: T_OTHER,
            keyed: &[(0.0, 0.8)],
            w: 0.01,
        },
        SymDef {
            code: T_NONE,
            keyed: &[],
            w: 0.02,
        },
    ],
};

pub const RWM: Layout = Layout {
    family: Family::Rwm,
    source: Source::Carrier,
    keyed_high: true,
    symbols: &[
        SymDef {
            code: T_SHORT,
            keyed: &[(0.0, 0.1)],
            w: 0.9,
        },
        SymDef {
            code: T_MINUTE,
            keyed: &[(0.0, 0.5)],
            w: 0.02,
        },
        // Unkeyed carrier minutes, and keyed-off silence.
        SymDef {
            code: T_OTHER,
            keyed: &[(0.0, 1.0)],
            w: 0.05,
        },
        SymDef {
            code: T_NONE,
            keyed: &[],
            w: 0.03,
        },
    ],
};

pub const CHU_TICKS: Layout = Layout {
    family: Family::ChuTicks,
    source: Source::Tick1000,
    keyed_high: true,
    symbols: &[
        SymDef {
            code: T_LONG,
            keyed: &[(0.0, 0.3)],
            w: 0.8,
        },
        SymDef {
            code: T_SHORT,
            keyed: &[(0.0, 0.01)],
            w: 0.15,
        },
        SymDef {
            code: T_MINUTE,
            keyed: &[(0.0, 0.5)],
            w: 0.02,
        },
        SymDef {
            code: T_HOUR,
            keyed: &[(0.0, 1.0)],
            w: 0.0,
        },
        SymDef {
            code: T_NONE,
            keyed: &[],
            w: 0.03,
        },
    ],
};

/// Fold length: one second of envelope.
const FOLD: usize = ENV_RATE as usize;
/// Envelope samples kept in the slicing buffer.
const KEEP: usize = 3 * FOLD;
/// Fold smoothing per sample (each bin is updated once a second, so this is
/// roughly an 8 second time constant).
const FOLD_ALPHA: f32 = 1.0 / 8.0;
/// Edge-to-noise ratio needed to call the second phase locked.
const LOCK_STRENGTH: f32 = 2.5;
/// Envelope samples ignored at start (filter warm-up).
const WARMUP: u64 = 100;
/// Milliseconds excluded around every template boundary (rise and fall).
const GUARD_MS: usize = 8;

/// One sliced second.
#[derive(Debug, Clone, Copy)]
pub struct SecondSym {
    /// Running second counter (consecutive seconds differ by 1).
    pub index: i64,
    /// Envelope index of the true top of this second (fractional).
    pub start: f64,
    pub code: u8,
    /// The runner-up symbol (a frame parser may take it where the best one
    /// cannot occur, e.g. a hole in a WWV data second after a fade).
    pub alt: u8,
    /// 0..1: 1 − best/runner-up residual.
    pub conf: f32,
    /// Keying SNR of this second, dB.
    pub snr_db: f32,
}

/// Second-sync state.
#[derive(Debug, Clone)]
pub struct Sync {
    fold: Vec<f32>,
    samples: u64,
    /// Phase of the true second, envelope samples mod FOLD.
    pub phase: Option<f64>,
    /// Edge-to-noise ratio of the last estimate.
    pub strength: f32,
}

impl Sync {
    fn new() -> Self {
        Self {
            fold: vec![0.0; FOLD],
            samples: 0,
            phase: None,
            strength: 0.0,
        }
    }

    fn push(&mut self, abs: u64, e: f32) {
        let b = (abs % FOLD as u64) as usize;
        // Skip the envelope filters' start-up transient.
        if self.samples < WARMUP {
            self.samples += 1;
            return;
        }
        if self.samples < WARMUP + FOLD as u64 {
            self.fold[b] = e;
        } else {
            self.fold[b] += FOLD_ALPHA * (e - self.fold[b]);
        }
        self.samples += 1;
    }

    /// Re-estimate the edge phase from the fold. `lead_ms` is where the
    /// earliest keyed interval starts within the second.
    fn estimate(&mut self, layout: &Layout) {
        if self.samples < WARMUP + 4 * FOLD as u64 {
            return;
        }
        let n = FOLD as i64;
        let at = |i: i64| self.fold[i.rem_euclid(n) as usize];
        // Coarse: circular correlation of the fold with the station's mean
        // keying pattern (every symbol equally likely), which uses the whole
        // pulse rather than one edge and survives a noisy fold.
        let tmpl = mean_pattern(layout);
        let tm = tmpl.iter().sum::<f32>() / FOLD as f32;
        let tc: Vec<(usize, f32)> = tmpl
            .iter()
            .enumerate()
            .map(|(i, &v)| (i, v - tm))
            .filter(|(_, v)| v.abs() > 1e-6)
            .collect();
        let lat = layout.source.latency_ms().round() as i64;
        let sign = if layout.keyed_high { 1.0 } else { -1.0 };
        let corr: Vec<f32> = (0..n)
            .map(|s| {
                sign * tc
                    .iter()
                    .map(|&(t, w)| w * at(s + lat + t as i64))
                    .sum::<f32>()
            })
            .collect();
        let (cs, _) = corr
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap();
        // Strength: the keying depth the fold shows at that shift over the
        // fold's residual noise (least-squares fit fold ≈ a + b·pattern).
        let shifted: Vec<f32> = (0..n).map(|t| at(cs as i64 + lat + t)).collect();
        let fm = shifted.iter().sum::<f32>() / FOLD as f32;
        let (mut cov, mut var) = (0.0f32, 0.0f32);
        for t in 0..FOLD {
            let p = tmpl[t] - tm;
            cov += p * (shifted[t] - fm);
            var += p * p;
        }
        let b = if var > 0.0 { cov / var } else { 0.0 };
        let res = (0..FOLD)
            .map(|t| {
                let r = shifted[t] - fm - b * (tmpl[t] - tm);
                r * r
            })
            .sum::<f32>()
            / FOLD as f32;
        self.strength = sign * b / res.sqrt().max(1e-9);
        // Fine: the steepest edge of the right polarity within ±12 ms of the
        // coarse estimate (derivative of a 3 ms smoothed fold).
        let sm = |i: i64| (at(i - 1) + at(i) + at(i + 1)) / 3.0;
        let lead_ms = lead_in(layout) * 1000.0;
        let expect = cs as i64 + lat + lead_ms.round() as i64;
        let d = |i: i64| sign * (sm(i + 2) - sm(i - 2));
        let (mut pk, mut pv) = (expect, f32::MIN);
        for i in expect - 25..=expect + 25 {
            let v = d(i);
            if v > pv {
                pv = v;
                pk = i;
            }
        }
        let (y0, y2) = (d(pk - 1), d(pk + 1));
        let den = y0 - 2.0 * pv + y2;
        let frac = if den.abs() > 1e-12 {
            0.5 * (y0 - y2) / den
        } else {
            0.0
        };
        let edge = pk as f64 + frac.clamp(-0.5, 0.5) as f64;
        // Edge = true second + lead-in + envelope latency.
        let true_sec = edge - lead_ms - layout.source.latency_ms();
        self.phase = if self.strength >= LOCK_STRENGTH {
            Some(true_sec.rem_euclid(FOLD as f64))
        } else {
            None
        };
    }
}

/// Fraction of a station's (ordinary) symbols keyed at each millisecond.
fn mean_pattern(layout: &Layout) -> Vec<f32> {
    let syms: Vec<&SymDef> = layout
        .symbols
        .iter()
        .filter(|s| s.keyed.iter().map(|k| k.1 - k.0).sum::<f32>() < 0.9)
        .collect();
    let total: f32 = syms.iter().map(|s| s.w).sum::<f32>().max(1e-6);
    (0..FOLD)
        .map(|t| {
            let ts = t as f32 / 1000.0;
            syms.iter()
                .filter(|s| keyed_at(s, ts))
                .map(|s| s.w)
                .sum::<f32>()
                / total
        })
        .collect()
}

/// Where the earliest keyed interval of a layout starts, seconds.
fn lead_in(layout: &Layout) -> f64 {
    layout
        .symbols
        .iter()
        .flat_map(|s| s.keyed.iter().map(|k| k.0))
        .fold(f32::INFINITY, f32::min)
        .min(0.5) as f64
}

/// Is millisecond `t` of the second keyed in symbol `s`?
fn keyed_at(s: &SymDef, t: f32) -> bool {
    s.keyed.iter().any(|&(a, b)| t >= a && t < b)
}

/// One layout running on one envelope.
pub struct Chain {
    pub layout: Layout,
    pub sync: Sync,
    buf: VecDeque<f32>,
    /// Absolute envelope index of `buf[0]`.
    base: u64,
    /// Envelope index of the next true second to slice.
    next_start: Option<f64>,
    next_index: i64,
    /// Tracked keyed / unkeyed envelope levels.
    lk: Option<f32>,
    lu: Option<f32>,
    /// Smoothed keying SNR, dB.
    pub snr_db: f32,
    /// Recent symbols (about two minutes).
    pub history: VecDeque<SecondSym>,
    /// Template-boundary guard mask per symbol (true = use this ms).
    use_ms: Vec<bool>,
}

impl Chain {
    pub fn new(layout: Layout) -> Self {
        // Exclude GUARD_MS around every template boundary of every symbol.
        let mut use_ms = vec![true; FOLD];
        for s in layout.symbols {
            for &(a, b) in s.keyed {
                for edge in [a, b] {
                    let c = (edge * 1000.0).round() as i64;
                    for t in c - GUARD_MS as i64..c + GUARD_MS as i64 {
                        if (0..FOLD as i64).contains(&t) {
                            use_ms[t as usize] = false;
                        }
                    }
                }
            }
        }
        for t in 0..GUARD_MS {
            use_ms[t] = false;
            use_ms[FOLD - 1 - t] = false;
        }
        Self {
            layout,
            sync: Sync::new(),
            buf: VecDeque::with_capacity(KEEP + FOLD),
            base: 0,
            next_start: None,
            next_index: 0,
            lk: None,
            lu: None,
            snr_db: f32::NAN,
            history: VecDeque::with_capacity(160),
            use_ms,
        }
    }

    /// Feed envelope samples starting at absolute index `abs0`. Returns the
    /// seconds sliced by this call.
    pub fn push(&mut self, abs0: u64, env: &[f32]) -> Vec<SecondSym> {
        let mut out = Vec::new();
        if self.buf.is_empty() {
            self.base = abs0;
        }
        for (i, &e) in env.iter().enumerate() {
            let abs = abs0 + i as u64;
            self.sync.push(abs, e);
            self.buf.push_back(e);
            if abs % FOLD as u64 == FOLD as u64 - 1 {
                self.sync.estimate(&self.layout);
                self.steer(abs);
            }
            if let Some(s) = self.try_slice() {
                out.push(s);
            }
        }
        while self.buf.len() > KEEP {
            self.buf.pop_front();
            self.base += 1;
        }
        out
    }

    /// Keep `next_start` on the fold's phase (start it on first lock, pull
    /// it at most 2 ms a second after that, reset on loss of lock).
    fn steer(&mut self, now: u64) {
        let Some(phase) = self.sync.phase else {
            if self.sync.strength < LOCK_STRENGTH * 0.5 {
                self.next_start = None;
            }
            return;
        };
        let latest = self.layout.source.latency_ms();
        match self.next_start {
            None => {
                // First whole second whose samples are still in the buffer.
                let earliest = self.base as f64 + latest + 1.0;
                let k = ((earliest - phase) / FOLD as f64).ceil();
                let s = phase + k * FOLD as f64;
                if s + FOLD as f64 + latest + 2.0 > now as f64 + 1.0 + FOLD as f64 {
                    // Nothing yet; the next second will do.
                }
                self.next_start = Some(s);
                self.next_index += 1000; // break continuity with old history
            }
            Some(ns) => {
                let err = (phase - ns).rem_euclid(FOLD as f64);
                let err = if err > FOLD as f64 / 2.0 {
                    err - FOLD as f64
                } else {
                    err
                };
                if err.abs() > 50.0 {
                    // Lost the old phase: restart on the new one.
                    self.next_start = None;
                    self.steer(now);
                } else {
                    self.next_start = Some(ns + err.clamp(-2.0, 2.0));
                }
            }
        }
    }

    fn try_slice(&mut self) -> Option<SecondSym> {
        let start = self.next_start?;
        let lat = self.layout.source.latency_ms();
        let first = (start + lat).round() as i64;
        let last = first + FOLD as i64; // exclusive
        let end_abs = self.base as i64 + self.buf.len() as i64;
        if last > end_abs {
            return None;
        }
        if first < self.base as i64 {
            // Fell out of the buffer (should not happen); skip a second.
            self.next_start = Some(start + FOLD as f64);
            self.next_index += 1;
            return None;
        }
        let off = (first - self.base as i64) as usize;
        let sec: Vec<f32> = (0..FOLD).map(|t| self.buf[off + t]).collect();
        let sym = self.classify(&sec, start);
        self.next_start = Some(start + FOLD as f64);
        self.next_index += 1;
        if let Some(s) = sym {
            if self.history.len() >= 150 {
                self.history.pop_front();
            }
            self.history.push_back(s);
        }
        sym
    }

    /// Initial level guesses from one second: keyed = mean over the
    /// earliest always-keyed stretch, unkeyed = mean over the latest
    /// never-keyed stretch.
    fn init_levels(&self, sec: &[f32]) -> Option<(f32, f32)> {
        let mut k_sum = 0.0;
        let mut k_n = 0;
        let mut u_sum = 0.0;
        let mut u_n = 0;
        let data_syms: Vec<&SymDef> = self
            .layout
            .symbols
            .iter()
            .filter(|s| !s.keyed.is_empty() && s.keyed.iter().map(|k| k.1 - k.0).sum::<f32>() < 0.9)
            .collect();
        for t in 0..FOLD {
            if !self.use_ms[t] {
                continue;
            }
            let ts = t as f32 / 1000.0;
            if data_syms.iter().all(|s| keyed_at(s, ts)) {
                k_sum += sec[t];
                k_n += 1;
            } else if data_syms.iter().all(|s| !keyed_at(s, ts)) {
                u_sum += sec[t];
                u_n += 1;
            }
        }
        if u_n == 0 {
            return None;
        }
        if k_n == 0 {
            // Short ticks (BPM 10 ms) sit inside the edge guard: take the
            // strongest millisecond of the second as the keyed level.
            let peak = sec.iter().cloned().fold(f32::MIN, f32::max);
            return Some((peak, u_sum / u_n as f32));
        }
        Some((k_sum / k_n as f32, u_sum / u_n as f32))
    }

    fn classify(&mut self, sec: &[f32], start: f64) -> Option<SecondSym> {
        if self.lk.is_none() || self.lu.is_none() {
            let (k, u) = self.init_levels(sec)?;
            self.lk = Some(k);
            self.lu = Some(u);
        }
        let (lk, lu) = (self.lk.unwrap(), self.lu.unwrap());
        let mut errs: Vec<(f32, usize)> = self
            .layout
            .symbols
            .iter()
            .enumerate()
            .map(|(j, s)| {
                let mut e = 0.0f32;
                for t in 0..FOLD {
                    if !self.use_ms[t] {
                        continue;
                    }
                    let p = if keyed_at(s, t as f32 / 1000.0) {
                        lk
                    } else {
                        lu
                    };
                    let r = sec[t] - p;
                    e += r * r;
                }
                (e, j)
            })
            .collect();
        errs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let (e1, j) = errs[0];
        let e2 = errs.get(1).map(|x| x.0).unwrap_or(e1 * 2.0);
        let alt = errs
            .get(1)
            .map(|x| self.layout.symbols[x.1].code)
            .unwrap_or(self.layout.symbols[j].code);
        let conf = if e2 > 0.0 {
            (1.0 - e1 / e2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let best = &self.layout.symbols[j];

        // Update levels from the chosen template.
        let (mut ks, mut kn, mut us, mut un) = (0.0f32, 0usize, 0.0f32, 0usize);
        for t in 0..FOLD {
            if !self.use_ms[t] {
                continue;
            }
            if keyed_at(best, t as f32 / 1000.0) {
                ks += sec[t];
                kn += 1;
            } else {
                us += sec[t];
                un += 1;
            }
        }
        // Track levels only from confident seconds, so a misread second
        // (a fade, a missed pulse) cannot drag them.
        // BPM's short and missing ticks differ only inside the edge guard,
        // so its ordinary seconds never look confident: track those anyway.
        let a = if conf > 0.3 || self.layout.family == Family::Bpm {
            0.25
        } else {
            0.0
        };
        if kn > 20 {
            self.lk = Some(lk + a * (ks / kn as f32 - lk));
        } else if best.keyed.iter().any(|k| k.0 < 0.05) {
            // A short tick (BPM 10 ms) is mostly inside the edge guard:
            // track the keyed level from its peak instead.
            let peak = sec[..50].iter().cloned().fold(f32::MIN, f32::max);
            self.lk = Some(lk + a * (peak - lk));
        }
        if un > 20 {
            self.lu = Some(lu + a * (us / un as f32 - lu));
        }
        let n_used = self.use_ms.iter().filter(|&&u| u).count().max(1);
        let sigma = (e1 / n_used as f32).sqrt().max(1e-9);
        let snr = 20.0 * ((lk - lu).abs() / sigma).max(1e-6).log10();
        self.snr_db = if self.snr_db.is_finite() {
            self.snr_db + 0.1 * (snr - self.snr_db)
        } else {
            snr
        };
        Some(SecondSym {
            index: self.next_index,
            start,
            code: best.code,
            alt,
            conf,
            snr_db: snr,
        })
    }

    /// The `n` consecutive seconds ending with second `index`, if all were
    /// sliced. (`push` returns several seconds at once for a long block, so
    /// the newest history entry is not always `index`.)
    pub fn run_ending(&self, index: i64, n: usize) -> Option<Vec<SecondSym>> {
        let end = self.history.iter().position(|x| x.index == index)? + 1;
        if end < n {
            return None;
        }
        let v: Vec<SecondSym> = self.history.range(end - n..end).copied().collect();
        if v.windows(2).all(|w| w[1].index == w[0].index + 1) {
            Some(v)
        } else {
            None
        }
    }
}
