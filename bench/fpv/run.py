#!/usr/bin/env python3
"""FPV detection benchmark: xng-mode-fpv against power-only scanners.

Generates synthetic 20 MS/s scenes with `fpv_bench sim`, runs xng's detector
(`fpv_bench run`) and two reference models on the same IQ, and scores them.

The reference models are this script's own implementation of the decision
rules those projects document. They are not those projects' code, and the
real things measure power in hardware:

  channel-power  PortaPack Mayhem "FPV Detect": power in 750 kHz at the
                 channel centre over a threshold in at least 4 of 5 looks,
                 and 3 dB over the neighbouring positions.
  band-level     OnAir's FPV channel scan and RX5808 RSSI scanners: power
                 within +-5 MHz of the channel centre 8 dB over the floor.

Both are given the true noise floor (measured from a noise-only file), which
a real scanner has to estimate.

usage: run.py <workdir> [--quick] [--offair <ntsc_clip.cf32>]
"""
import json
import os
import subprocess
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
BENCH = os.path.join(ROOT, "target", "release", "examples", "fpv_bench")
RATE = 20e6
CENTER = 5_798_000_000  # F4 (5800 MHz) sits 2 MHz above the centre
TARGET_OFF = 2e6
SECONDS = 0.5
NFFT = 4096


def sim(path, seed, emitters, seconds=SECONDS, rate=RATE):
    subprocess.run([BENCH, "sim", path, str(rate), str(seconds), str(seed)] + emitters, check=True)


def run_xng(path, rate=RATE, center=CENTER):
    out = subprocess.run([BENCH, "run", path, str(rate), str(center)], check=True, capture_output=True, text=True)
    rows = [json.loads(line) for line in out.stdout.splitlines() if line.strip()]
    return [r for r in rows if r["kind"] == "detect"], next(r for r in rows if r["kind"] == "summary")


def looks(path, n_looks=5):
    """Average spectrum of each of `n_looks` equal stretches of the file."""
    x = np.fromfile(path, dtype=np.complex64)
    per = len(x) // n_looks
    win = np.hanning(NFFT).astype(np.float32)
    out = []
    for k in range(n_looks):
        seg = x[k * per:(k + 1) * per]
        frames = seg[: len(seg) // NFFT * NFFT].reshape(-1, NFFT)[::4]  # a quarter of the frames is plenty
        p = (np.abs(np.fft.fftshift(np.fft.fft(frames * win, axis=1), axes=1)) ** 2).mean(axis=0)
        out.append(p / (win ** 2).sum())
    return np.array(out)  # power per bin; white noise of unit power reads 1.0


def band(p, off_hz, half_hz):
    lo = int((off_hz - half_hz) / RATE * NFFT + NFFT / 2)
    hi = int((off_hz + half_hz) / RATE * NFFT + NFFT / 2)
    return p[..., max(lo, 0):min(hi, NFFT)].mean(axis=-1)


def channel_power_model(lk, floor, off_hz, threshold_db=6.0):
    centre = 10 * np.log10(band(lk, off_hz, 375e3) / floor)
    hits = int((centre > threshold_db).sum())
    sides = [o for o in (off_hz - 8e6, off_hz + 8e6) if abs(o) < 8.5e6]
    neighbour = max(10 * np.log10(band(lk, o, 375e3).mean() / floor) for o in sides) if sides else -99.0
    return hits >= 4 and centre.mean() >= neighbour + 3.0


def band_level_model(lk, floor, off_hz, threshold_db=8.0):
    return 10 * np.log10(band(lk.mean(axis=0), off_hz, 5e6) / floor) > threshold_db


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    quick = "--quick" in sys.argv
    offair = sys.argv[sys.argv.index("--offair") + 1] if "--offair" in sys.argv else None
    if offair in args:
        args.remove(offair)
    work = args[0]
    os.makedirs(work, exist_ok=True)
    f = os.path.join(work, "scene.cf32")
    seeds = range(1, 3 if quick else 6)

    sim(f, 99, [])
    floor = float(looks(f).mean())

    def trial(seed, emitters, want=None):
        """Run every detector on one scene. `want` is the true channel label."""
        sim(f, seed, emitters)
        det, summary = run_xng(f)
        lk = looks(f)
        if want is None:
            x = any(d["video"] for d in det)
            x_any = bool(det)
        else:
            x = any(want in d.get("channels", []) and d["video"] for d in det)
            x_any = x
        return {
            "xng": x,
            "xng_any": x_any,
            "xng_det": det,
            "channel_power": bool(channel_power_model(lk, floor, TARGET_OFF)),
            "band_level": bool(band_level_model(lk, floor, TARGET_OFF)),
            "realtime_x": summary["realtime_x"],
        }

    results = {"rate": RATE, "seconds": SECONDS, "seeds": len(seeds), "sensitivity": [], "rejection": [], "identify": {}}

    # 1. Detection against carrier-to-noise ratio (carrier over the noise in 10 MHz).
    cnrs = [-9, -6, -3, 0, 3, 6, 9, 12, 15] if not quick else [-6, 0, 6, 12]
    std_ok = std_n = 0
    for cnr in cnrs:
        row = {"cnr_db": cnr, "xng": 0, "channel_power": 0, "band_level": 0, "n": 0}
        for std in ("pal", "ntsc"):
            for seed in seeds:
                t = trial(seed, [f"vtx:{TARGET_OFF}:{cnr}:{std}"], want="F4")
                for k in ("xng", "channel_power", "band_level"):
                    row[k] += int(t[k])
                row["n"] += 1
                for d in t["xng_det"]:
                    if d["video"] and d.get("standard"):
                        std_n += 1
                        std_ok += int(d["standard"] == std)
        results["sensitivity"].append(row)
        print(row, flush=True)
    results["identify"]["standard_correct"] = [std_ok, std_n]

    # 2. Things that are not analog video, on the same channel, 20 dB up.
    others = {
        "noise only": [],
        "Wi-Fi-like bursts (8 MHz, 40% duty)": [f"ofdm:{TARGET_OFF}:20:8e6:0.002:0.005"],
        "continuous OFDM video link (10 MHz)": [f"ofdm:{TARGET_OFF}:20:10e6:1:1"],
        "bare carrier": [f"cw:{TARGET_OFF}:20"],
        "frequency hopper (5 MHz span)": [f"hop:{TARGET_OFF}:20:5e6:64:0.00002"],
    }
    for name, em in others.items():
        row = {"scene": name, "xng_video": 0, "xng_any": 0, "channel_power": 0, "band_level": 0, "n": 0}
        for seed in seeds:
            t = trial(seed, em)
            row["xng_video"] += int(t["xng"])
            row["xng_any"] += int(t["xng_any"])
            row["channel_power"] += int(t["channel_power"])
            row["band_level"] += int(t["band_level"])
            row["n"] += 1
        results["rejection"].append(row)
        print(row, flush=True)

    # 3. A transmitter next to Wi-Fi: is it still found, and named right?
    row = {"scene": "PAL VTX 12 dB with Wi-Fi bursts 7 MHz below", "xng": 0, "n": 0}
    for seed in seeds:
        t = trial(seed, [f"vtx:{TARGET_OFF}:12:pal", f"ofdm:{TARGET_OFF - 7e6}:20:6e6:0.002:0.005"], want="F4")
        row["xng"] += int(t["xng"])
        row["n"] += 1
        results["realtime_x"] = t["realtime_x"]
    results["mixed"] = row
    print(row, flush=True)

    # 4. The off-air clip (PySDR's 10 MS/s NTSC recording at 5925 MHz, E7).
    if offair:
        det, _ = run_xng(offair, rate=10e6, center=5_925_000_000)
        results["offair"] = [
            {k: d.get(k) for k in ("channel_label", "standard", "video", "confidence", "line_corr", "snr_db", "bandwidth_hz")}
            for d in det
        ]
        print(results["offair"], flush=True)

    os.remove(f)
    with open(os.path.join(work, "results.json"), "w") as out:
        json.dump(results, out, indent=1)
    print("wrote", os.path.join(work, "results.json"))


if __name__ == "__main__":
    main()
