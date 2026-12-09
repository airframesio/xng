#!/usr/bin/env bash
# Side-by-side decode counts on the DJI DroneID corpus: xng against the
# RUB-SysSec/DroneSecurity offline receiver, on the recordings as published
# and with white noise added.
#
# Needs: bench/fetch-droneid.sh run first, python3 with venv, git, network.
# The reference is cloned at a pinned commit into $WORK and run unmodified
# (a small launcher restores the scalar aliases NumPy 1.24 removed). It is
# AGPL-3.0 and is only executed here, never linked or copied.
#
# Usage: bench/droneid-compare.sh [recording] [burst-power-dBFS]
#   defaults: mini2_sm -36.7 (the level xng reports for its bursts)
# Output columns: added-noise SNR over the 50 MS/s band (dB; "clean" = as
# published), noise seed, xng records, reference records with a good CRC.
set -euo pipefail
cd "$(dirname "$0")/.."
REC="${1:-mini2_sm}"
PWR="${2:--36.7}"
CAP="$PWD/bench/data/droneid/$REC"
WORK="${WORK:-/tmp/xng-droneid-compare}"
REF_COMMIT=9ff819843bee48fb140a0704ec78aff757896dea
[ -f "$CAP" ] || { echo "missing $CAP: run bench/fetch-droneid.sh"; exit 1; }

cargo build --release -q -p xng-mode-droneid --example droneid_decode
XNG="$PWD/target/release/examples/droneid_decode"

mkdir -p "$WORK"
if [ ! -d "$WORK/DroneSecurity" ]; then
  git clone -q https://github.com/RUB-SysSec/DroneSecurity "$WORK/DroneSecurity"
  git -C "$WORK/DroneSecurity" checkout -q "$REF_COMMIT"
fi
if [ ! -x "$WORK/venv/bin/python" ]; then
  python3 -m venv "$WORK/venv"
  "$WORK/venv/bin/pip" install -q numpy scipy bitarray crcmod matplotlib setuptools
fi
PY="$WORK/venv/bin/python"
cat > "$WORK/run_ref.py" <<'P'
import sys, runpy
import numpy as np
for name, t in (("complex", complex), ("float", float), ("int", int), ("bool", bool)):
    if not hasattr(np, name):
        setattr(np, name, t)
script = sys.argv[1]
sys.argv = sys.argv[1:]
sys.path.insert(0, script.rsplit("/", 1)[0])
runpy.run_path(script, run_name="__main__")
P
cat > "$WORK/add_noise.py" <<'P'
import sys
import numpy as np
cap, out, pwr, snr, seed = sys.argv[1], sys.argv[2], float(sys.argv[3]), float(sys.argv[4]), int(sys.argv[5])
x = np.fromfile(cap, dtype=np.complex64)
rng = np.random.default_rng(seed)
sigma = np.sqrt(10 ** ((pwr - snr) / 10) / 2)
n = (rng.standard_normal(len(x), dtype=np.float32) + 1j * rng.standard_normal(len(x), dtype=np.float32)) * sigma
(x + n).astype(np.complex64).tofile(out)
P

count() {
  local x r
  x=$("$XNG" "$1" 50e6 auto 2>/dev/null | grep -c '"decoded":true' || true)
  r=$(cd "$WORK/DroneSecurity" && MPLBACKEND=Agg timeout 600 "$PY" "$WORK/run_ref.py" \
        src/droneid_receiver_offline.py -i "$1" 2>&1 | grep -o "CRC OK: [0-9]*" | awk '{s+=$3} END{print s+0}')
  echo "$x $r"
}

echo "snr_db seed xng reference"
echo "clean - $(count "$CAP")"
for snr in 15 10 5 0 -4 -8 -9 -10; do
  for seed in 1 2 3; do
    "$PY" "$WORK/add_noise.py" "$CAP" "$WORK/noisy.cf32" "$PWR" "$snr" "$seed"
    echo "$snr $seed $(count "$WORK/noisy.cf32")"
  done
done
rm -f "$WORK/noisy.cf32"
