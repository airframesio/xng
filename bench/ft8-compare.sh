#!/usr/bin/env bash
# Side-by-side FT8 / FT4 decode counts, CPU time and peak memory: xng
# against WSJT-X's jt9 (and ft8_lib's decode_ft8 when FT8_LIB_DECODE names
# it) on the same recordings.
#
# Usage:
#   bench/ft8-compare.sh DIR...            # FT8: WAVs of one 15 s period each
#   bench/ft8-compare.sh --ft4 DIR...      # FT4: 7.5 s periods
#   bench/ft8-compare.sh                   # every set in $XNG_CORPUS/iq/ft8 and iq/ft4
#   add --list to print the messages only one side decoded
#
# The recordings are real receiver audio (see docs/notes/FT8.md for the
# sets and their sources). jt9 comes from the `wsjtx` package; it is run at
# its deepest setting (-d 3), at its default audio range and at xng's. Every
# decoder sees the files of a set in time order in one run, so each may use
# what it heard in earlier periods, as it would on the air; xng and jt9 are
# also run with that memory off (jt9: one process per file).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -q -p xng-mode-ft8 --examples
BIN="$PWD/target/release/examples/ft8_wav"
if [ $# -eq 0 ]; then
  : "${XNG_CORPUS:?give directories of WAV files, or set XNG_CORPUS}"
  for d in "$XNG_CORPUS"/iq/ft8/*/; do
    echo "== FT8 $(basename "$d")"
    python3 bench/tools/ft8_compare.py "$BIN" "$d"
  done
  for d in "$XNG_CORPUS"/iq/ft4/*/; do
    echo "== FT4 $(basename "$d")"
    python3 bench/tools/ft8_compare.py --ft4 "$BIN" "$d"
  done
  exit 0
fi
python3 bench/tools/ft8_compare.py "$BIN" "$@"
