# Scale a mono s16le file by 0.25 and add white Gaussian noise:
#   addnoise.py <in> <out> <sigma> [seed]
import sys, numpy as np
x = np.fromfile(sys.argv[1], dtype='<i2').astype(np.float64)
rng = np.random.default_rng(int(sys.argv[4]) if len(sys.argv) > 4 else 12345)
y = 0.25 * x + rng.normal(0, float(sys.argv[3]), x.size)
np.clip(np.round(y), -32768, 32767).astype('<i2').tofile(sys.argv[2])
