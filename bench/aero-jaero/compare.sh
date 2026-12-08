#!/bin/bash
# compare.sh <file.s16> <bitrate> <center_hz> <sigma> <seeds> <decoder...>
# Adds white noise (scaled input 0.25 + N(0, sigma), seeds 1..N) to a mono
# 48 kHz s16le recording and sums, over the seeds, the unique ISU user-data
# units each decoder recovered, plus decode CPU ms. Decoders: "jaero"
# ($JAERO_HARNESS) or a path to xng's `bench` example binary.
f=$1; fb=$2; fc=$3; s=$4; seeds=$5; shift 5
HERE=$(cd "$(dirname "$0")" && pwd)
J=${JAERO_HARNESS:-/tmp/aero-bench/harness/jaero-harness}
export QT_QPA_PLATFORM=offscreen
for seed in $(seq 1 "$seeds"); do
  n=$(mktemp --suffix=.s16)
  if [ "$s" = 0 ]; then cp "$f" "$n"; else python3 "$HERE/addnoise.py" "$f" "$n" "$s" "$seed"; fi
  for d in "$@"; do
    e=$(mktemp)
    case $d in
      jaero) out=$("$J" "$n" "$fb" "$fc" 2>"$e");;
      *) out=$("$d" "$n" 48000 "$fc" 2>"$e");;
    esac
    u=$(echo "$out" | grep ^ISU | cut -f3 | sort -u | wc -l)
    echo "$(basename "$d") $u $(sed -n 's/.*cpu_ms=\([0-9]*\).*/\1/p' "$e")"
    rm -f "$e"
  done
  rm -f "$n"
done | awk -v s="$s" '{a[$1]+=$2; c[$1]+=$3} END {for (k in a) printf "sigma=%s %s isu=%d cpu_ms=%d\n", s, k, a[k], c[k]}' | sort
