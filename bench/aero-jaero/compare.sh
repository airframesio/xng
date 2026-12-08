#!/bin/bash
# compare.sh <file.s16> <bitrate> <center_hz> <sigma> <seeds> <decoder...>
# Adds white noise (scaled input 0.25 + N(0, sigma), seeds 1..N) to a mono
# 48 kHz s16le recording and sums, over the seeds, the unique ISU user-data
# units each decoder recovered, plus decode wall time (elapsed_ms; measure
# CPU with `time` around a single decoder run). Decoders: "jaero"
# ($JAERO_HARNESS) or a path to xng's `bench` example binary; each is
# reported under the name given on the command line.
set -euo pipefail
f=$1; fb=$2; fc=$3; s=$4; seeds=$5; shift 5
HERE=$(cd "$(dirname "$0")" && pwd)
J=${JAERO_HARNESS:-/tmp/aero-bench/harness/jaero-harness}
export QT_QPA_PLATFORM=offscreen
fail() { echo "compare.sh: $1" >&2; [ -n "${2:-}" ] && cat "$2" >&2; exit 1; }
results=$(mktemp)
trap 'rm -f "$results"' EXIT
for seed in $(seq 1 "$seeds"); do
  n=$(mktemp --suffix=.s16)
  if [ "$s" = 0 ]; then
    cp "$f" "$n" || fail "cannot copy $f"
  else
    python3 "$HERE/addnoise.py" "$f" "$n" "$s" "$seed" || fail "addnoise failed for seed $seed"
  fi
  for d in "$@"; do
    e=$(mktemp)
    case $d in
      jaero) out=$("$J" "$n" "$fb" "$fc" 2>"$e") || fail "$d failed (seed $seed)" "$e";;
      *) out=$("$d" "$n" 48000 "$fc" 2>"$e") || fail "$d failed (seed $seed)" "$e";;
    esac
    ms=$(sed -n 's/.*elapsed_ms=\([0-9]*\).*/\1/p' "$e")
    [ -n "$ms" ] || fail "$d printed no elapsed_ms (seed $seed)" "$e"
    u=$( (echo "$out" | grep '^ISU' || true) | cut -f3 | sort -u | wc -l)
    printf '%s\t%s\t%s\n' "$d" "$u" "$ms" >>"$results"
    rm -f "$e"
  done
  rm -f "$n"
done
awk -F'\t' -v s="$s" '{a[$1]+=$2; c[$1]+=$3} END {for (k in a) printf "sigma=%s %s isu=%d elapsed_ms=%d\n", s, k, a[k], c[k]}' "$results" | sort
