//! Per-stage CPU attribution for the ACARS decode pipeline.
//!
//! Regenerates the budget table the optimisation work is prioritised from.
//! Run this **before** deciding what to optimise — three confident hypotheses
//! about where the time went have already turned out wrong (bin-count pruning,
//! `atan2`, and "the LPF is over-specified"), each caught only by measuring.
//!
//! ```bash
//! cargo run --release -p xng-mode-acars --example cpu_budget
//! ```
//!
//! Absolute percentages are machine-specific; the **shares** are what transfer.
//! Numbers are "% of one core" to decode a 16-channel 2.4 MS/s stream in real
//! time, i.e. wall time / capture duration. Stages are measured in isolation
//! and will not sum exactly to the end-to-end figure (allocation, cache
//! behaviour, and the deframer/message path live in the difference).

use num_complex::Complex;
use std::time::Instant;
use xng_dsp::{lowpass_taps, ChannelizedDdc, Fir, Nco, Oversample, PfbChannelizer};
use xng_mode_acars::demod::MskDemod;
use xng_mode_acars::modulate::{burst_iq, FrameSpec};
use xng_mode_acars::{AcarsMultiChannelDecoder, CHANNEL_PASSBAND_HZ, CHANNEL_RATE};

const FS: f64 = 2_400_000.0;
const DUR_S: f64 = 4.0;
/// The real 16-channel US ACARS plan, around a 131.1375 MHz capture centre.
const CENTER_HZ: f64 = 131_137_500.0;
const PLAN_MHZ: [f64; 16] = [
    130.425, 130.45, 130.55, 130.825, 130.85, 131.125, 131.25, 131.425, 131.45, 131.475, 131.525,
    131.55, 131.65, 131.725, 131.825, 131.85,
];
/// The demod's mix frequency (MSK tone midpoint); see `demod::TONE_MID_HZ`.
const TONE_MID_HZ: f64 = 1_800.0;

fn pct(ms: f64) -> f64 {
    ms / (DUR_S * 1000.0) * 100.0
}

/// Best-of-N wall time in ms, with one untimed warm-up.
fn best<F: FnMut()>(mut f: F) -> f64 {
    f();
    let mut b = f64::INFINITY;
    for _ in 0..5 {
        let t = Instant::now();
        f();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        if ms < b {
            b = ms;
        }
    }
    b
}

fn line(label: &str, ms: f64) {
    println!("{label:<34}{ms:8.1} ms  {:5.2}%", pct(ms));
}

/// Extracts `(M, taps_per_branch)` out of `ChannelizedDdc::describe()`'s
/// `"M={m} {Oversample:?} tpb={tpb} bin_rate=... filter=... resample=..."`
/// text — its only public accessor for the bank geometry a from-scratch
/// `PfbChannelizer` needs to replicate to time the polyphase + FFT stage in
/// isolation. Panics if the format ever changes shape.
fn parse_bank_geometry(desc: &str) -> (usize, usize) {
    let field = |key: &str| -> usize {
        desc.split(key)
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|tok| tok.parse().ok())
            .unwrap_or_else(|| panic!("could not parse {key:?} out of describe() {desc:?}"))
    };
    (field("M="), field("tpb="))
}

fn noise(n: usize) -> Vec<Complex<f32>> {
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut nx = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s as f32 / u64::MAX as f32) * 2.0 - 1.0
    };
    (0..n).map(|_| Complex::new(nx() * 0.01, nx() * 0.01)).collect()
}

/// A burst on every channel, filling the whole capture: the pathological
/// 100%-duty case. Real ACARS never looks like this (see the duty-cycle note
/// at the end of the run) — it exists to bound the squelch's worst case.
fn all_channels_busy(n: usize, offs: &[f64]) -> Vec<Complex<f32>> {
    let mut cap = noise(n);
    for (c, &off) in offs.iter().enumerate() {
        let spec = FrameSpec {
            mode: '2',
            tail: "N471XG",
            ack: None,
            label: "H1",
            block_id: '3',
            msg_num: Some("M42A"),
            flight: Some("XG0042"),
            text: "CPU BUDGET BUSY-CHANNEL PAYLOAD",
            etb: false,
        };
        let burst = burst_iq(&spec, FS, off, 0.4);
        // Repeat back to back, staggered per channel so the bursts do not all
        // start together, until the capture is full.
        let mut at = c * 4_096;
        while at < n {
            for (i, s) in burst.iter().enumerate() {
                if at + i >= n {
                    break;
                }
                cap[at + i] += s;
            }
            at += burst.len();
        }
    }
    cap
}

fn main() {
    let n = (FS * DUR_S) as usize;
    let cap = noise(n);
    let offs: Vec<f64> = PLAN_MHZ.iter().map(|f| f * 1e6 - CENTER_HZ).collect();
    let nch = offs.len();
    println!("ACARS CPU budget — {nch} ch, {FS:.0} S/s, {DUR_S} s capture (noise)\n");

    if let Ok(mut fc) = AcarsMultiChannelDecoder::new(FS, &offs) {
        let t = best(|| {
            fc.process(&cap);
        });
        line(&format!("TOTAL end-to-end, default ({})", fc.describe_front()), t);
    }

    // The rest of the budget breaks down the channelizer front end (the
    // fallback when no fast-convolution block size serves the rate).
    let Ok(mut full) =
        AcarsMultiChannelDecoder::new_channelized_with_oversample(FS, &offs, Oversample::Twice)
    else {
        eprintln!("could not build the multi-channel decoder for this plan");
        return;
    };
    let total = best(|| {
        full.process(&cap);
    });
    line("TOTAL end-to-end, channelizer", total);

    // The rows below have to time the 2x oversampled bank, not a critically
    // sampled one, or "back end = total - front" is charging the wrong stage
    // for the oversample's extra polyphase/FFT work.
    let front_desc = full.describe_front();
    assert!(
        front_desc.starts_with("channelized "),
        "this plan's decoder picked {front_desc:?}, not the channelizer; the front-end/polyphase \
         rows below assume the channelizer front end"
    );
    let Ok(mut cd) = ChannelizedDdc::with_oversample(
        FS,
        CHANNEL_RATE,
        &offs,
        CHANNEL_PASSBAND_HZ,
        Oversample::Twice,
    ) else {
        eprintln!("could not build the channelizer front end");
        return;
    };
    let cd_desc = cd.describe();
    assert_eq!(
        format!("channelized {cd_desc}"),
        front_desc,
        "this ChannelizedDdc must match the decoder's channelizer front end exactly"
    );
    let mut chans: Vec<Vec<Complex<f32>>> = vec![Vec::new(); nch];
    let front = best(|| {
        cd.process(&cap, &mut chans);
    });
    line(&format!("  front end (ChannelizedDdc, {cd_desc})"), front);

    // `cd`'s bin count/taps-per-branch, parsed out of `describe()` (its only
    // public accessor for them): this bank has to match the geometry
    // `ChannelizedDdc::new` actually chose above (2x oversampled) — the old
    // hardcoded PFB_BINS/PFB_TAPS_PER_BRANCH matched the CRITICALLY sampled
    // chooser, a different bank the decoder never builds here, which
    // misattributed its cost to the front end instead of the back end.
    let (pfb_bins, pfb_taps_per_branch) = parse_bank_geometry(&cd_desc);
    let mut pfb = PfbChannelizer::with_oversample(pfb_bins, pfb_taps_per_branch, Oversample::Twice);
    // `ChannelizedDdc` only pushes the bins its channels snap to, so restrict
    // this bank the same way (same nearest-bin rule as `ChannelizedDdc::build`)
    // or the subtraction below charges the front end for pushes it skips.
    let spacing = FS / pfb_bins as f64;
    let mut active: Vec<usize> = offs
        .iter()
        .map(|off| (off / spacing).round().rem_euclid(pfb_bins as f64) as usize)
        .collect();
    active.sort_unstable();
    active.dedup();
    pfb.set_active_bins(&active);
    let mut bins: Vec<Vec<Complex<f32>>> = vec![Vec::new(); pfb_bins];
    let pfb_ms = best(|| {
        for b in bins.iter_mut() {
            b.clear();
        }
        pfb.process(&cap, &mut bins);
    });
    line(
        &format!(
            "    polyphase + FFT ({}/{pfb_bins} bins, 2x, tpb={pfb_taps_per_branch})",
            active.len()
        ),
        pfb_ms,
    );
    line("    per-channel finish", front - pfb_ms);
    line("  back end (demod + deframe)", total - front);

    // Demod internals, at the 24 kHz channel rate, x nch.
    let chan = chans.first().cloned().unwrap_or_default();
    if chan.is_empty() {
        eprintln!("no channel output to profile");
        return;
    }
    let mut demods: Vec<MskDemod> = (0..nch).map(|_| MskDemod::new()).collect();
    let mut bits = Vec::new();
    let demod_ms = best(|| {
        for d in demods.iter_mut() {
            bits.clear();
            d.process(&chan, &mut bits);
        }
    });
    line("    demod x nch", demod_ms);

    // Split the demod line into the cheap always-on part (envelope + EMAs) and
    // the expensive per-sample part (LPF + NCO). A presence gate would have to
    // pay the former and could skip the latter, so this split sizes that
    // opportunity — see the note printed at the end.
    let env_ms = best(|| {
        for _ in 0..nch {
            let (mut level, mut dc, mut nf) = (0.0f32, 0.0f32, 0.0f32);
            for x in &chan {
                let e = x.norm();
                let p = e * e;
                level += 0.005 * (p - level);
                dc += 0.005 * (e - dc);
                if nf == 0.0 {
                    nf = p;
                } else if p < nf * 8.0 {
                    nf += 0.002 * (p - nf);
                } else {
                    nf *= 1.000_02;
                }
            }
            std::hint::black_box((level, dc, nf));
        }
    });
    line("      envelope + EMAs (always on)", env_ms);

    // Both stages below reuse their buffers across repetitions, the way
    // `MskDemod` does (`self.filtered.clear()` / `self.mixed` in place). An
    // earlier version allocated a fresh output `Vec` per FIR call and cloned
    // the whole channel per NCO call, which timed ~12 MB of memcpy and a
    // realloc chain per repetition as if it were filter cost — these are the
    // lines the optimisation order is read off, so the setup has to stay out
    // of them.
    let mut lpfs: Vec<Fir> =
        (0..nch).map(|_| Fir::new(lowpass_taps(1300.0 / CHANNEL_RATE, 121))).collect();
    let mut lpf_out: Vec<Complex<f32>> = Vec::with_capacity(chan.len());
    let lpf_ms = best(|| {
        for f in lpfs.iter_mut() {
            lpf_out.clear();
            f.process(&chan, &mut lpf_out);
            std::hint::black_box(lpf_out.len());
        }
    });
    line("      audio LPF (gateable)", lpf_ms);

    // The real demod mixes the buffer it just built, in place, with a
    // long-lived NCO — so neither the copy nor the `Nco::new` belongs here.
    let mut ncos: Vec<Nco> = (0..nch).map(|_| Nco::new(TONE_MID_HZ, CHANNEL_RATE)).collect();
    let mut mixbuf: Vec<Complex<f32>> = chan.clone();
    let nco_ms = best(|| {
        for nco in ncos.iter_mut() {
            nco.mix(&mut mixbuf);
            std::hint::black_box(mixbuf.len());
        }
    });
    line("      NCO mix (gateable)", nco_ms);

    println!(
        "\nACARS channels are idle 87-99% of the time (a 50-char message is\n\
         ~254 ms; 30 msg/min is 12.7% busy), so the two 'gateable' lines are\n\
         almost entirely spent on noise. Nothing in this branch acts on that;\n\
         the split is here to size the opportunity and to make the CPU claims\n\
         in the commit messages reproducible."
    );

    // The squelch's saving is entirely a function of duty cycle, so the single
    // number above (an all-idle capture) is only half the picture. Measure the
    // two ends of the range, and at each end measure the gate both active and
    // pinned open. Pinned open is the pre-squelch pipeline, so comparing
    // within a column is the saving and comparing the pinned rows across
    // columns is a sanity check. Timing two different captures against each
    // other says nothing — the bursts change the deframer's workload too.
    println!("\n-- squelch: idle vs busy --\n");
    let busy_cap = all_channels_busy(n, &offs);

    // Count frames as well as time. A timing table alone cannot tell a
    // genuine saving from a gate that has gone deaf: a squelch that dropped
    // every burst under sustained traffic would show up here as the fastest
    // configuration of all. The busy arms are checked for decode below.
    let run = |cap: &[Complex<f32>], hold: bool| -> Option<(f64, usize)> {
        let mut d = AcarsMultiChannelDecoder::new(FS, &offs).ok()?;
        d.hold_squelch_open(hold);
        let ms = best(|| {
            d.process(cap);
        });
        let mut fresh = AcarsMultiChannelDecoder::new(FS, &offs).ok()?;
        fresh.hold_squelch_open(hold);
        let frames: usize = fresh.process(cap).iter().map(|(_, f)| f.len()).sum();
        Some((ms, frames))
    };
    let (Some((idle_on, _)), Some((idle_off, _)), Some((busy_on, busy_on_f)), Some((busy_off, busy_off_f))) = (
        run(&cap, false),
        run(&cap, true),
        run(&busy_cap, false),
        run(&busy_cap, true),
    ) else {
        return;
    };

    println!("{:<24}{:>12}{:>12}", "capture", "gate on", "pinned open");
    let row = |name: &str, on: f64, off: f64| {
        println!("{name:<24}{:>11.2}%{:>11.2}%   {:+.0}%", pct(on), pct(off), (on - off) / off * 100.0);
    };
    row("all channels idle", idle_on, idle_off);
    row("all channels busy", busy_on, busy_off);

    println!("\nframes decoded on the busy capture: {busy_on_f} gated, {busy_off_f} pinned open");
    if busy_on_f == 0 || busy_off_f == 0 {
        println!("  *** BROKEN: the busy capture decoded nothing — the timings below it");
        println!("  *** are measuring a pipeline that is not working, not a saving.");
    } else if busy_on_f * 10 < busy_off_f * 9 {
        println!(
            "  *** GATE IS DEAF: gated decoded {busy_on_f} against {busy_off_f} pinned open."
        );
        println!("  *** A faster 'busy' row here is a regression, not an optimisation.");
    } else {
        println!("  (within 10% of each other, so the busy timing is a like-for-like saving)");
    }
    println!(
        "\n'all channels busy' is every channel transmitting back to back — no\n\
         real band looks like that; it bounds the worst case. A live receiver\n\
         sits near the idle row. The pinned-open column is the pre-squelch\n\
         pipeline, so the last column is what the squelch actually buys."
    );
}
