#!/usr/bin/env bash
# Fetch the one public off-air analog FPV recording we know of: the 50 ms,
# 10 MS/s NTSC clip at 5925 MHz (channel E7) from PySDR's "Analog FPV Video
# Signals" chapter (Marc Lichtman, https://pysdr.org/content/fpv_video.html).
# PySDR is CC BY-NC-SA 4.0, so the clip is fetched here, not stored in this
# repository. A copy in xng-corpus (iq/fpv/) is used first when present.
#
# Usage: bench/fpv/fetch-offair.sh [dir]   (default bench/data)
set -euo pipefail
cd "$(dirname "$0")/../.."
DIR="${1:-bench/data}"
FILE=fpv_ntsc_e7_5925MHz_10Msps.cf32
SUM=8c2333aeadfa5e137d1cc6eea932a193979756e7af8ce41046ada3142481b581
URL=https://raw.githubusercontent.com/777arc/PySDR/refs/heads/master/figure-generating-scripts/ntsc_remy_10MHz_5925Hz_500ksamples_cf32.iq
mkdir -p "$DIR"
dst="$DIR/$FILE"
if [ ! -f "$dst" ]; then
  if [ -n "${XNG_CORPUS:-}" ] && [ -f "$XNG_CORPUS/iq/fpv/$FILE" ]; then
    cp "$XNG_CORPUS/iq/fpv/$FILE" "$dst"
  else
    curl -fsSL --retry 3 -o "$dst" "$URL"
  fi
fi
echo "$SUM  $dst" | sha256sum -c --status || { echo "CHECKSUM MISMATCH: $dst"; rm -f "$dst"; exit 1; }
echo "ok: $dst"
