#!/usr/bin/env python3
"""FM-modulate discriminator audio (any ffmpeg-readable file) onto 24 kS/s
cs8 IQ, so a scanner recording runs through xng's IQ path.
Usage: fm_audio_to_cs8.py <audio> <out.cs8> [deviation_hz]"""
import subprocess, sys
import numpy as np

src, dst = sys.argv[1], sys.argv[2]
dev = float(sys.argv[3]) if len(sys.argv) > 3 else 2400.0
pcm = subprocess.run(["ffmpeg", "-loglevel", "error", "-i", src, "-ac", "1", "-ar", "24000",
                      "-f", "s16le", "-"], check=True, capture_output=True).stdout
x = np.frombuffer(pcm, dtype=np.int16).astype(float)
x /= max(1.0, np.max(np.abs(x)))
iq = 0.7 * np.exp(1j * np.cumsum(2 * np.pi * dev * x / 24000.0))
out = np.empty(2 * len(iq), np.int8)
out[0::2] = np.round(iq.real * 127)
out[1::2] = np.round(iq.imag * 127)
out.tofile(dst)
