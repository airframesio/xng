//! One SDR, several modes: a station file may list more than one
//! `[[session]]` with the same `sdr`. The radio is opened once, at a sample
//! rate and center that hold every session's channels, and each session
//! reads the same samples through its own [`IqSource`] handle. The decoders
//! downstream don't know the capture is shared.
//!
//! [`plan`] works out the shared capture (pure, so it is tested without a
//! radio); [`split`] fans one source out to the sessions.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use num_complex::Complex;
use xng_sdr::{IqSource, SdrError};
use xng_types::Mode;

use crate::commands::scan::{self, RateCaps};

/// Part of the capture that keeps channels clear of the anti-alias roll-off
/// at its edges (the same 80% the mode plans use).
const USABLE: f64 = 0.8;

/// RTL-SDRs advertise up to 3.2 MS/s but drop samples above 2.4 MS/s on
/// most hosts and hubs, so a shared capture never asks for more.
pub const RTL_MAX_RATE: f64 = 2_400_000.0;

/// One session of a shared radio, as the station file resolved it.
#[derive(Debug, Clone)]
pub struct Member {
    pub mode: Mode,
    /// Channels the file or the mode plan gave (Hz). Empty with `auto`.
    pub channels: Vec<u64>,
    /// The session listed no channels: pick from the mode's plan, near the
    /// other sessions' channels.
    pub auto: bool,
}

/// The capture every member shares.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedPlan {
    pub sample_rate: f64,
    pub center_hz: u64,
    /// Each member's channels, in member order.
    pub channels: Vec<Vec<u64>>,
}

/// Highest rate the radio offers (capped for RTL-SDRs), or None when it
/// can't be asked.
pub fn max_rate(caps: &RateCaps, rtl: bool) -> Option<f64> {
    let top = match caps {
        RateCaps::Discrete(r) => r.iter().copied().max().map(f64::from),
        RateCaps::Ranges(r) => r.iter().map(|&(_, hi, _)| hi).reduce(f64::max),
        RateCaps::Unknown => None,
    }?;
    Some(if rtl { top.min(RTL_MAX_RATE) } else { top })
}

fn span(chans: &[u64]) -> u64 {
    match (chans.iter().min(), chans.iter().max()) {
        (Some(lo), Some(hi)) => hi - lo,
        _ => 0,
    }
}

/// Rate a set of channels needs: their spread inside the usable part of the
/// capture, with room for the widest channel at each edge.
fn rate_needed(all: &[u64], members: &[Member]) -> f64 {
    let s = span(all) as f64;
    let edge = members
        .iter()
        .map(|m| scan::passband(m.mode))
        .fold(0.0, f64::max);
    let ch = members
        .iter()
        .map(|m| scan::channel_rate(m.mode))
        .fold(0.0, f64::max);
    (s / USABLE).max(s + 2.0 * edge).max(ch)
}

/// Smallest rate at or above `need` the radio offers, preferring one every
/// member's channel rate divides (no resampling), never above `cap`.
fn pick_rate(caps: &RateCaps, members: &[Member], need: f64, cap: f64) -> Option<f64> {
    let mut rates: Vec<f64> = match caps {
        RateCaps::Discrete(r) => r.iter().map(|&x| x as f64).collect(),
        RateCaps::Ranges(ranges) => {
            // Steps of 24 kHz cover every DDC mode's channel rate multiple
            // that matters here; the range ends are kept too.
            let mut out = Vec::new();
            for &(lo, hi, _) in ranges {
                let mut r = (lo / 24_000.0).ceil() * 24_000.0;
                while r <= hi + 1e-6 && out.len() < 100_000 {
                    out.push(r);
                    r += 24_000.0;
                }
                out.push(lo);
                out.push(hi);
            }
            out
        }
        RateCaps::Unknown => {
            // Nothing to ask: the widest plan rate of the members, when it
            // is enough.
            let r = members
                .iter()
                .map(|m| scan::plan(m.mode).0)
                .fold(0.0, f64::max);
            return (r >= need && r <= cap).then_some(r);
        }
    };
    rates.retain(|&r| r >= need - 1e-6 && r <= cap + 1e-6);
    rates.sort_by(|a, b| a.partial_cmp(b).unwrap());
    rates.dedup();
    let clean = |r: f64| {
        members.iter().all(|m| {
            let ch = scan::channel_rate(m.mode);
            ch <= 1.0 || (r / ch).fract().abs() < 1e-9
        })
    };
    // A clean rate up to 25% above the smallest one is worth the extra
    // samples; beyond that the DDC resamples.
    let first = *rates.first()?;
    rates
        .iter()
        .copied()
        .find(|&r| clean(r) && r <= first * 1.25)
        .or(Some(first))
}

/// Work out the shared capture for `members` on a radio whose rates are
/// `caps` (capped at `cap`). `budget` limits channels picked from a plan.
pub fn plan(
    members: &[Member],
    caps: &RateCaps,
    cap: f64,
    budget: usize,
) -> anyhow::Result<SharedPlan> {
    anyhow::ensure!(
        members.len() > 1,
        "a shared capture needs two or more sessions"
    );
    if let Some(m) = members
        .iter()
        .find(|m| matches!(m.mode, Mode::Adsb | Mode::Uat))
    {
        anyhow::bail!(
            "{} decodes the whole capture at one frequency, so it can't share a radio with other modes",
            m.mode
        );
    }
    let usable = cap * USABLE;
    let mut chosen: Vec<Option<Vec<u64>>> = members
        .iter()
        .map(|m| (!m.auto).then(|| m.channels.clone()))
        .collect();

    // Plan channels for the automatic members, narrowest plan first, each
    // as close as possible to what is already chosen.
    let mut order: Vec<usize> = (0..members.len()).filter(|&i| members[i].auto).collect();
    order.sort_by_key(|&i| span(&scan::plan(members[i].mode).1));
    for i in order {
        let mode = members[i].mode;
        let fixed: Vec<u64> = chosen.iter().flatten().flatten().copied().collect();
        let picked = if fixed.is_empty() {
            let own = scan::plan(mode).0.min(cap);
            scan::auto_window(mode, own, budget)
                .map(|(_, c)| c)
                .unwrap_or_default()
        } else {
            let mid = (*fixed.iter().min().unwrap() + *fixed.iter().max().unwrap()) / 2;
            let mut plan_ch = scan::plan(mode).1;
            plan_ch.sort_by_key(|f| (*f as i64 - mid as i64).unsigned_abs());
            let mut all = fixed.clone();
            let mut got = Vec::new();
            for f in plan_ch {
                if got.len() >= budget {
                    break;
                }
                all.push(f);
                if (span(&all) as f64) <= usable {
                    got.push(f);
                } else {
                    all.pop();
                }
            }
            got.sort_unstable();
            got
        };
        anyhow::ensure!(
            !picked.is_empty(),
            "no {mode} channels fit in one capture with the other modes on this radio ({:.1} MHz wide); list {mode} channels near them or give {mode} its own radio",
            usable / 1e6
        );
        chosen[i] = Some(picked);
    }

    let channels: Vec<Vec<u64>> = chosen.into_iter().map(Option::unwrap_or_default).collect();
    for (m, c) in members.iter().zip(&channels) {
        anyhow::ensure!(
            !c.is_empty(),
            "{} has no channels; list them for this session",
            m.mode
        );
    }
    let all: Vec<u64> = channels.iter().flatten().copied().collect();
    // Never narrower than any member would capture on its own radio, so
    // each decoder sees the rate it is tuned and tested at.
    let own = members
        .iter()
        .map(|m| scan::plan(m.mode).0)
        .fold(0.0, f64::max)
        .min(cap);
    let need = rate_needed(&all, members).max(own);
    let sample_rate = pick_rate(caps, members, need, cap).ok_or_else(|| {
        let lo = *all.iter().min().unwrap() as f64 / 1e6;
        let hi = *all.iter().max().unwrap() as f64 / 1e6;
        anyhow::anyhow!(
            "{} need {:.3} to {:.3} MHz in one capture ({:.2} MS/s); this radio offers up to {:.2} MS/s",
            members.iter().map(|m| m.mode.to_string()).collect::<Vec<_>>().join(" + "),
            lo,
            hi,
            need / 1e6,
            cap / 1e6
        )
    })?;
    let center_hz = crate::tuning::centroid_off_dc(&all, true);
    Ok(SharedPlan {
        sample_rate,
        center_hz,
        channels,
    })
}

// ---- Fan-out ---------------------------------------------------------------

/// Chunks each reader may fall behind before it starts losing them.
const QUEUE: usize = 32;
/// Samples read from the radio per chunk.
const CHUNK: usize = 65_536;

type Chunk = Arc<[Complex<f32>]>;

struct Handle {
    rx: Receiver<Chunk>,
    pending: Option<(Chunk, usize)>,
    rate: f64,
    center: u64,
    /// Set when the reader stopped on an error (otherwise end of stream).
    failure: Arc<Mutex<Option<String>>>,
}

impl IqSource for Handle {
    fn sample_rate(&self) -> f64 {
        self.rate
    }
    fn center_freq_hz(&self) -> u64 {
        self.center
    }
    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if self.pending.is_none() {
            match self.rx.recv() {
                Ok(c) => self.pending = Some((c, 0)),
                Err(_) => {
                    return Err(match self.failure.lock().unwrap().clone() {
                        Some(e) => SdrError::Device(e),
                        None => SdrError::EndOfStream,
                    })
                }
            }
        }
        let (chunk, off) = self.pending.as_mut().expect("pending chunk");
        let n = (chunk.len() - *off).min(buf.len());
        buf[..n].copy_from_slice(&chunk[*off..*off + n]);
        *off += n;
        if *off >= chunk.len() {
            self.pending = None;
        }
        Ok(n)
    }
}

/// Share `source` between `n` readers. A thread reads the radio and hands
/// every reader the same chunks. With `lossless` a slow reader holds the
/// others back (files); otherwise it misses chunks while it catches up, as
/// it would with its own radio overflowing, and the others carry on.
pub fn split(
    mut source: Box<dyn IqSource>,
    n: usize,
    lossless: bool,
    label: String,
) -> Vec<Box<dyn IqSource>> {
    let rate = source.sample_rate();
    let center = source.center_freq_hz();
    let failure = Arc::new(Mutex::new(None));
    let mut txs: Vec<Option<SyncSender<Chunk>>> = Vec::with_capacity(n);
    let mut out: Vec<Box<dyn IqSource>> = Vec::with_capacity(n);
    for _ in 0..n {
        let (tx, rx) = sync_channel(QUEUE);
        txs.push(Some(tx));
        out.push(Box::new(Handle {
            rx,
            pending: None,
            rate,
            center,
            failure: failure.clone(),
        }));
    }
    std::thread::Builder::new()
        .name("xng-shared-sdr".into())
        .spawn(move || {
            let mut buf = vec![Complex::new(0.0f32, 0.0f32); CHUNK];
            let mut errors = 0u32;
            let mut dropped = vec![0u64; txs.len()];
            loop {
                let got = match source.read(&mut buf) {
                    Ok(0) => continue,
                    Ok(got) => {
                        errors = 0;
                        got
                    }
                    Err(SdrError::EndOfStream) => break,
                    Err(e) => {
                        errors += 1;
                        if errors >= 10 {
                            *failure.lock().unwrap() =
                                Some(format!("{label}: giving up after {errors} consecutive read errors: {e}"));
                            break;
                        }
                        tracing::warn!("{label}: read error ({errors}/10): {e}");
                        continue;
                    }
                };
                let chunk: Chunk = Arc::from(&buf[..got]);
                for (k, slot) in txs.iter_mut().enumerate() {
                    let Some(tx) = slot else { continue };
                    let gone = if lossless {
                        tx.send(chunk.clone()).is_err()
                    } else {
                        match tx.try_send(chunk.clone()) {
                            Ok(()) => false,
                            Err(TrySendError::Full(_)) => {
                                dropped[k] += 1;
                                if dropped[k].is_power_of_two() {
                                    tracing::warn!(
                                        "{label}: session {} is falling behind the shared radio ({} chunk(s) missed); the host may be short of CPU",
                                        k + 1,
                                        dropped[k]
                                    );
                                }
                                false
                            }
                            Err(TrySendError::Disconnected(_)) => true,
                        }
                    };
                    if gone {
                        *slot = None;
                    }
                }
                if txs.iter().all(Option::is_none) {
                    break;
                }
            }
        })
        .expect("spawn shared SDR reader");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACARS_EU: [u64; 3] = [131_525_000, 131_725_000, 131_825_000];

    fn m(mode: Mode, channels: &[u64]) -> Member {
        Member {
            mode,
            channels: channels.to_vec(),
            auto: channels.is_empty(),
        }
    }

    #[test]
    fn acars_and_vdl2_share_an_airspy() {
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let p = plan(
            &[m(Mode::AcarsPoa, &ACARS_EU), m(Mode::Vdl2, &[])],
            &caps,
            10e6,
            16,
        )
        .unwrap();
        assert_eq!(p.sample_rate, 10e6);
        assert_eq!(p.channels[0], ACARS_EU);
        assert!(!p.channels[1].is_empty());
        let all: Vec<u64> = p.channels.iter().flatten().copied().collect();
        assert!(span(&all) as f64 <= 8e6);
        for f in all {
            assert!((f as f64 - p.center_hz as f64).abs() < p.sample_rate * 0.45);
        }
    }

    #[test]
    fn acars_and_vdl2_do_not_fit_an_rtl() {
        let caps = RateCaps::Ranges(vec![
            (225_001.0, 300_000.0, 0.0),
            (900_001.0, 3_200_000.0, 0.0),
        ]);
        let err = plan(
            &[m(Mode::AcarsPoa, &ACARS_EU), m(Mode::Vdl2, &[])],
            &caps,
            RTL_MAX_RATE,
            16,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("no vdl2 channels fit") || err.contains("VDL2") || err.contains("fit"),
            "{err}"
        );
    }

    #[test]
    fn ais_and_vdes_share_an_rtl_at_a_low_rate() {
        let caps = RateCaps::Ranges(vec![
            (225_001.0, 300_000.0, 0.0),
            (900_001.0, 3_200_000.0, 0.0),
        ]);
        let p = plan(
            &[m(Mode::Ais, &[]), m(Mode::Vdes, &[])],
            &caps,
            RTL_MAX_RATE,
            16,
        )
        .unwrap();
        assert!(p.sample_rate <= RTL_MAX_RATE);
        assert!(p.sample_rate >= 900_000.0);
        assert!(!p.channels[0].is_empty() && !p.channels[1].is_empty());
    }

    #[test]
    fn whole_capture_modes_never_share() {
        let caps = RateCaps::Discrete(vec![10_000_000]);
        assert!(plan(&[m(Mode::Adsb, &[]), m(Mode::Uat, &[])], &caps, 10e6, 16).is_err());
    }

    #[test]
    fn too_wide_explicit_channels_are_explained() {
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let err = plan(
            &[
                m(Mode::AcarsPoa, &[129_125_000]),
                m(Mode::Vdl2, &[136_975_000]),
            ],
            &caps,
            6e6,
            16,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("offers up to 6.00 MS/s"), "{err}");
    }

    struct Ramp {
        n: usize,
        left: usize,
    }
    impl IqSource for Ramp {
        fn sample_rate(&self) -> f64 {
            1e6
        }
        fn center_freq_hz(&self) -> u64 {
            100_000_000
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            if self.left == 0 {
                return Err(SdrError::EndOfStream);
            }
            let k = buf.len().min(self.left).min(1000);
            for (i, s) in buf[..k].iter_mut().enumerate() {
                *s = Complex::new((self.n + i) as f32, 0.0);
            }
            self.n += k;
            self.left -= k;
            Ok(k)
        }
    }

    #[test]
    fn every_reader_gets_every_sample_in_order() {
        let handles = split(
            Box::new(Ramp { n: 0, left: 10_000 }),
            3,
            true,
            "test".into(),
        );
        let threads: Vec<_> = handles
            .into_iter()
            .map(|mut h| {
                std::thread::spawn(move || {
                    assert_eq!(h.sample_rate(), 1e6);
                    let mut got = Vec::new();
                    let mut buf = vec![Complex::new(0.0, 0.0); 777];
                    loop {
                        match h.read(&mut buf) {
                            Ok(n) => got.extend(buf[..n].iter().map(|c| c.re as usize)),
                            Err(SdrError::EndOfStream) => break,
                            Err(e) => panic!("{e}"),
                        }
                    }
                    got
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), (0..10_000).collect::<Vec<_>>());
        }
    }
}
