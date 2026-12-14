#!/usr/bin/env bash
# Side-by-side WSPR decode counts, CPU time and peak memory: xng against
# WSJT-X's wsprd (default, -d and -d -o 4) on the same recordings, with each
# decoder's memory of earlier periods on and off.
#
# Usage:
#   bench/wspr-compare.sh [--dial MHZ] DIR...   # WAVs of one 2-minute period each
#   bench/wspr-compare.sh                       # every set in $XNG_CORPUS/iq/wspr
#   add --list to print the messages only one side decoded
#
# The recordings are real receiver audio (docs/notes/WSPR.md lists the sets
# and their sources). wsprd comes from the `wsjtx` package.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -q -p xng-mode-wspr --examples
BIN="$PWD/target/release/examples/wspr_wav"
if [ $# -eq 0 ]; then
  : "${XNG_CORPUS:?give directories of WAV files, or set XNG_CORPUS}"
  for d in "$XNG_CORPUS"/iq/wspr/*/; do
    echo "== WSPR $(basename "$d")"
    python3 bench/tools/wspr_compare.py "$BIN" "$d"
  done
  exit 0
fi
python3 bench/tools/wspr_compare.py "$BIN" "$@"
