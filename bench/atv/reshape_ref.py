#!/usr/bin/env python3
"""Reference point for the analog video benchmark: the "reshape" receiver.

This is the method of the public walk-throughs of analog FPV reception
(PySDR chapter 25, SigDigger's symbol view, the "from scratch" write-ups):
FM-discriminate, low-pass at 3 MHz, cut the stream into lines of a fixed
length, stretch the result between its darkest and brightest values and show
it in gray. Those tools leave finding the start of the picture to the user,
so this script is GIVEN the true start time and line rate of the synthetic
transmitter: it is the best that method can do, with perfect timing.

Written for this benchmark from the description of the method; no code from
any of those projects. Needs numpy.

  reshape_ref.py capture.cf32 --rate 20e6 --standard pal --start 0.0123 \
      --card pal_card.ppm [--xng xng_frame.ppm] [--out ref.pgm]

Prints one JSON line with the luma PSNR of the reference picture (and of
xng's picture, when given) against the transmitted card.
"""
import argparse
import json
import sys

import numpy as np

STD = {
    # line period s, lines per frame, picture (w, h), active start s,
    # active length s, first picture line of field 1 / field 2 (0-based
    # line index within the frame)
    "pal": (64e-6, 625, (768, 576), 10.5e-6, 52.0e-6, 22, 335),
    "ntsc": (286.0 / 4.5e6, 525, (640, 480), 9.4e-6, 52.6e-6, 22, 285),
}


def read_ppm(path):
    with open(path, "rb") as f:
        assert f.readline().strip() == b"P6"
        w, h = map(int, f.readline().split())
        f.readline()
        return np.frombuffer(f.read(), dtype=np.uint8).reshape(h, w, 3).astype(np.float64)


def luma(rgb):
    return (0.299 * rgb[..., 0] + 0.587 * rgb[..., 1] + 0.114 * rgb[..., 2]) / 255.0


def psnr(a, b):
    mse = float(np.mean((a - b) ** 2))
    return 99.0 if mse <= 0 else -10.0 * np.log10(mse)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("capture")
    ap.add_argument("--rate", type=float, required=True)
    ap.add_argument("--standard", choices=STD, required=True)
    ap.add_argument("--start", type=float, required=True, help="frame time of the first sample, s")
    ap.add_argument("--card", required=True)
    ap.add_argument("--xng")
    ap.add_argument("--out")
    a = ap.parse_args()

    line_s, frame_lines, (w, h), act0, act_len, first1, first2 = STD[a.standard]
    x = np.fromfile(a.capture, dtype=np.complex64)
    v = np.angle(x[1:] * np.conj(x[:-1]))
    # 301-tap low-pass at 3 MHz, as in the walk-through.
    n = np.arange(301) - 150
    fc = 3.0e6 / a.rate
    taps = 2 * fc * np.sinc(2 * fc * n) * np.hamming(301)
    taps /= taps.sum()
    v = np.convolve(v, taps, mode="same")

    frame_s = line_s * frame_lines
    # The last whole frame in the capture, like xng's last picture.
    t_end = len(v) / a.rate + a.start
    k = int(np.floor(t_end / frame_s)) - 1
    img = np.zeros((h, w))
    xs = (np.arange(w) + 0.5) / w * act_len + act0
    idx = np.arange(len(v))
    for row in range(h):
        line = (first1 if row % 2 == 0 else first2) + row // 2
        t = k * frame_s + line * line_s + xs - a.start
        # v[i] is the frequency between samples i and i + 1.
        img[row] = np.interp(t * a.rate - 0.5, idx, v)
    # The walk-through stretches between the minimum and the maximum; the
    # 0.1 % and 99.9 % points are kinder to it when there is noise.
    lo, hi = np.percentile(img, [0.1, 99.9])
    img = np.clip((img - lo) / max(hi - lo, 1e-12), 0.0, 1.0)

    card = luma(read_ppm(a.card))
    out = {"standard": a.standard, "rate": a.rate, "reference_luma_psnr_db": round(psnr(img, card), 2)}
    if a.xng:
        out["xng_luma_psnr_db"] = round(psnr(luma(read_ppm(a.xng)), card), 2)
    if a.out:
        with open(a.out, "wb") as f:
            f.write(b"P5\n%d %d\n255\n" % (w, h))
            f.write((img * 255 + 0.5).astype(np.uint8).tobytes())
    json.dump(out, sys.stdout)
    print()


if __name__ == "__main__":
    main()
