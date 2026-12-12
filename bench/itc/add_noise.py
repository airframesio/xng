"""Make noisy copies of the real base channel recording for the weak-signal
comparison in docs/notes/ITC.md.

Adds white noise to the IQ WAV at its own rate, then resamples to 96 kS/s
(xng, OpenITC) and 192 kS/s (itcmon's s2p in full rate mode), so every
decoder gets the same signal and the same noise. The level is given as burst
power over noise power in 16 kHz, the full rate symbol rate.

Usage: add_noise.py PositiveTrainControl_..._IQ.wav outdir snr_db [snr_db ...]
Writes outdir/n<snr>_96k.cf32 and outdir/n<snr>_192k.cf32."""
import struct
import sys

import numpy as np

src, outdir = sys.argv[1], sys.argv[2]
raw = open(src, "rb").read()
pos = 12
while pos < len(raw) - 8:
    chunk, size = raw[pos:pos + 4], struct.unpack("<I", raw[pos + 4:pos + 8])[0]
    if chunk == b"fmt ":
        fs = struct.unpack("<HHI", raw[pos + 8:pos + 16])[2]
    if chunk == b"data":
        start, length = pos + 8, size
    pos += 8 + size + (size & 1)
x = np.frombuffer(raw[start:start + length], dtype="<i2").reshape(-1, 2).astype(np.float64)
clean = x[:, 0] + 1j * x[:, 1]
# Burst power: the base transmits about 7% of the time, so the 97th
# percentile of the smoothed power is inside a burst.
power = np.convolve(np.abs(clean) ** 2, np.ones(64) / 64, "same")
burst = np.percentile(power, 97)


def resample(c, rate):
    """Changes the rate in the frequency domain: pads the spectrum to go
    up, keeps its middle to go down."""
    n = len(c)
    m = int(round(n * rate / fs))
    spectrum = np.fft.fftshift(np.fft.fft(c))
    if m >= n:
        out = np.zeros(m, complex)
        out[(m - n) // 2:(m - n) // 2 + n] = spectrum
    else:
        out = spectrum[(n - m) // 2:(n - m) // 2 + m]
    return np.fft.ifft(np.fft.ifftshift(out)) * (m / n)


rng = np.random.default_rng(1)
noise = (rng.standard_normal(len(clean)) + 1j * rng.standard_normal(len(clean))) / np.sqrt(2)
for snr in [float(s) for s in sys.argv[3:]]:
    variance = burst / 10 ** (snr / 10) * fs / 16000
    noisy = clean + noise * np.sqrt(variance)
    for rate in (96000, 192000):
        y = resample(noisy, rate) / 32768
        np.column_stack([y.real, y.imag]).astype("<f4").tofile(f"{outdir}/n{snr:g}_{rate // 1000}k.cf32")
