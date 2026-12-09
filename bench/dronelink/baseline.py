#!/usr/bin/env python3
"""Energy-and-shape baseline for the drone link benchmark.

This is NOT one of the reference tools. It is a small detector written from
the method the passive drone-band monitors describe in their documentation
(sdr-scanner's README, DragonSig's and AerixRF's stage 1): per 40 ms block,
take the noise floor, the occupied bandwidth, the duty cycle, the burst count
and the spectral flatness above an 8 dB threshold, put the block in a class,
and alarm after three alarm-class blocks in a row:

  FHSS           short narrow bursts, 10-75 % duty, three or more per block
  TELEMETRY      rare narrow bursts, under 10 % duty
  VIDEO_DIGITAL  8-30 MHz wide, on air at least 60 % of the block
  WIFI           15-30 MHz wide, flat, bursty (no alarm)
  NARROW/UNKNOWN anything else (no alarm)

It only watches the bands those tools watch (433, 868, 915 MHz, 1.2, 2.4,
5.2 and 5.8 GHz). It gives the benchmark a yardstick for what block-level
energy features can and cannot tell apart; it names no link family.

usage: baseline.py <in> <rate> <center_hz> [cf32|cs16]   -> one JSON object
"""
import json
import sys

import numpy as np

BANDS = [(430e6, 440e6), (860e6, 870e6), (902e6, 928e6), (1080e6, 1360e6),
         (2400e6, 2483.5e6), (5150e6, 5350e6), (5645e6, 5950e6)]
ALARM = {"FHSS", "TELEMETRY", "VIDEO_DIGITAL"}


def classify(block, rate, nfft=1024):
    frames = len(block) // nfft
    x = block[: frames * nfft].reshape(frames, nfft) * np.hanning(nfft)
    p = np.abs(np.fft.fftshift(np.fft.fft(x, axis=1), axes=1)) ** 2
    # Average four frames so one noisy cell does not count as signal.
    f4 = frames // 4
    p = p[: f4 * 4].reshape(f4, 4, nfft).mean(axis=1)
    floor = np.median(p) / 0.92  # median to mean of a four-frame average
    mask = p > floor * 10 ** 0.8
    mask[:, nfft // 2 - 1: nfft // 2 + 2] = False  # LO spur
    on = mask.sum(axis=1) >= 3
    if on.sum() == 0:
        return "NONE"
    bin_hz = rate / nfft
    widths = mask[on].sum(axis=1) * bin_hz
    width = float(np.median(widths))
    duty = float(on.mean())
    bursts = int(np.sum(on[1:] & ~on[:-1]) + (1 if on[0] else 0))
    spec = p[on].mean(axis=0)
    used = spec[spec > floor * 10 ** 0.8]
    flat = float(np.exp(np.mean(np.log(used))) / np.mean(used)) if len(used) > 4 else 0.0
    if width >= 8e6:
        if duty >= 0.6 and width <= 30e6:
            return "VIDEO_DIGITAL"
        if width >= 15e6 and flat >= 0.5:
            return "WIFI"
        return "UNKNOWN"
    if width <= 3e6:
        if 0.10 <= duty <= 0.75 and bursts >= 3:
            return "FHSS"
        if duty < 0.10:
            return "TELEMETRY"
        return "NARROW"
    return "UNKNOWN"


def main():
    path, rate, center = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
    fmt = sys.argv[4] if len(sys.argv) > 4 else "cf32"
    watched = any(lo <= center <= hi for lo, hi in BANDS)
    n = int(rate * 0.04)
    classes, alarm_at, run = [], None, 0
    with open(path, "rb") as f:
        i = 0
        while True:
            if fmt == "cs16":
                raw = np.fromfile(f, dtype="<i2", count=2 * n).astype(np.float32) / 32768
                block = raw[0::2][: len(raw) // 2] + 1j * raw[1::2]
            else:
                block = np.fromfile(f, dtype=np.complex64, count=n)
            if len(block) < n:
                break
            c = classify(block, rate) if watched else "NONE"
            classes.append(c)
            run = run + 1 if c in ALARM else 0
            if run >= 3 and alarm_at is None:
                alarm_at = (i + 1) * 0.04
            i += 1
    counts = {c: classes.count(c) for c in sorted(set(classes))}
    top = max((c for c in counts if c in ALARM), key=lambda c: counts[c], default=None)
    print(json.dumps({"alarm": alarm_at is not None, "alarm_after_s": alarm_at,
                      "class": top if alarm_at is not None else None, "blocks": counts}))


if __name__ == "__main__":
    main()
