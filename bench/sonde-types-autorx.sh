#!/usr/bin/env bash
# xng vs radiosonde_auto_rx on the same samples, for the sonde types whose
# auto_rx chain is not fsk_demod + rs41mod (that one is bench/sonde-weak.sh):
#
#   rs11g      Meisei RS-11G, 48 kS/s cs16 IQ. auto_rx's default chain
#              (meisei_experimental = True): fsk_demod --cs16 -s -b -15000
#              -u 15000 2 48000 2400 | meisei100mod --softin --json --ptu --ecc
#   lms6-1680  LMS6-1680, 500 kS/s cf32 IQ. auto_rx's default chain
#              (lms6-1680_experimental = False): 240 kS/s cs16 into
#              mk2a1680mod --iq 0.0 --lpIQ --lpbw 160 --decFM --dc --crc --json
#
# Both decoders get the very same files: the clean excerpt and noisy copies
# at each Eb/N0 (radiosonde_auto_rx's noise method, see
# crates/xng-mode-sonde/examples/types_sweep.rs). auto_rx's binaries are
# built from a radiosonde_auto_rx checkout (auto_rx/build.sh) and stay
# outside this repository; it is GPL and is only run, never copied.
#
#   AUTORX=/path/to/radiosonde_auto_rx/auto_rx \
#     bench/sonde-types-autorx.sh rs11g /path/to/decode_IQ_SPY04_MEISEI_2023-02-17T113808Z.bin
#   AUTORX=... bench/sonde-types-autorx.sh lms6-1680 /path/to/lms6-1680_500k_float.bin
#
# AUTORX is the directory holding fsk_demod, meisei100mod and mk2a1680mod.
# Options (env): FROM, TO, STEP (dB), SEEDS, EXCERPT (seconds to use, empty
# = whole file), SKIP (seconds into the file), THRESHOLD (dB, signal
# variance level threshold, default -100 = none), KEEP=1 keeps the files.
set -euo pipefail
cd "$(dirname "$0")/.."

TYPE="${1:?type: rs11g or lms6-1680}"
IN="${2:?input recording}"
AUTORX="${AUTORX:?AUTORX must point at the auto_rx directory with the built decoders}"
SEEDS="${SEEDS:-2}"
SKIP="${SKIP:-0}"
# Both transmit continuously: no level threshold for the signal variance,
# as auto_rx's generate_lowsnr.py does for continuous types.
THRESHOLD="${THRESHOLD:--100}"

case "$TYPE" in
rs11g)
  FROM="${FROM:-10}" TO="${TO:-24}" STEP="${STEP:-1}"
  sweep=(--kind rs11g --format cs16 --rate 48000)
  ;;
lms6-1680)
  FROM="${FROM:-8}" TO="${TO:-20}" STEP="${STEP:-1}"
  sweep=(--kind lms6 --format cf32 --rate 500000 --baud 9616 --l-band --write-rate 240000)
  ;;
*)
  echo "unknown type $TYPE (rs11g or lms6-1680)" >&2
  exit 2
  ;;
esac
[ -n "${EXCERPT:-}" ] && sweep+=(--seconds "$EXCERPT")

dir=$(mktemp -d)
if [ -z "${KEEP:-}" ]; then trap 'rm -rf "$dir"' EXIT; else echo "files in $dir" >&2; fi

cargo build --release -q -p xng-mode-sonde --example types_sweep
./target/release/examples/types_sweep --input "$IN" "${sweep[@]}" --skip "$SKIP" \
  --from "$FROM" --to "$TO" --step "$STEP" --seeds "$SEEDS" --threshold-db "$THRESHOLD" \
  --write "$dir" --json >"$dir/xng.jsonl"

# auto_rx's chain on one cs16 file: one JSON telemetry line per frame.
autorx() {
  case "$TYPE" in
  rs11g)
    "$AUTORX/fsk_demod" --cs16 -s -b -15000 -u 15000 --stats=5 2 48000 2400 "$1" - </dev/null 2>/dev/null |
      "$AUTORX/meisei100mod" --softin --json --ptu --ecc 2>/dev/null
    ;;
  lms6-1680)
    "$AUTORX/mk2a1680mod" --iq 0.0 --lpIQ --lpbw 160 --decFM --dc --crc --json - 240000 16 <"$1" 2>/dev/null
    ;;
  esac
}

# Distinct frames (frame number and position) in auto_rx's JSON lines.
# With a second file, only frames also in that one (the clean decode)
# count; the others are printed to stderr as wrong.
frames() {
  python3 -I - "$@" <<'EOF'
import json, sys
def keys(path):
    out = set()
    for line in open(path):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            j = json.loads(line)
        except ValueError:
            continue
        if "frame" not in j:
            continue
        out.add((j["frame"], round(j.get("lat", 0), 4), round(j.get("lon", 0), 4)))
    return out
got = keys(sys.argv[1])
if len(sys.argv) > 2:
    ref = keys(sys.argv[2])
    print(len(got & ref), len(got - ref))
else:
    print(len(got), 0)
EOF
}

autorx "$dir/clean.cs16" >"$dir/autorx_clean.jsonl"
read -r a_ref _ < <(frames "$dir/autorx_clean.jsonl")
x_ref=$(head -1 "$dir/xng.jsonl" | python3 -I -c "import json,sys;print(json.load(sys.stdin)['reference'])")
secs=$(head -1 "$dir/xng.jsonl" | python3 -I -c "import json,sys;print(json.load(sys.stdin)['seconds'])")
echo "# $TYPE $IN (${secs} s from ${SKIP} s): clean frames xng $x_ref, auto_rx $a_ref; $SEEDS seeds"
printf '%7s %9s %9s %7s %7s\n' "Eb/N0" "xng" "auto_rx" "xng_bad" "ar_bad"

tail -n +2 "$dir/xng.jsonl" >"$dir/points.jsonl"
: >"$dir/table.txt"
exec 3<"$dir/points.jsonl"
while read -r line <&3; do
  e=$(python3 -I -c "import json,sys;print('%.1f'%json.loads(sys.argv[1])['ebno_db'])" "$line")
  x=$(python3 -I -c "import json,sys;print('%.2f'%json.loads(sys.argv[1])['frames'])" "$line")
  xb=$(python3 -I -c "import json,sys;print('%.2f'%json.loads(sys.argv[1])['wrong'])" "$line")
  tot=0 bad=0
  for ((s = 0; s < SEEDS; s++)); do
    f=$(printf '%s/%s_%04.1fdB_s%d.cs16' "$dir" "${sweep[1]}" "$e" "$s")
    autorx "$f" >"$dir/autorx.jsonl"
    read -r good wrong < <(frames "$dir/autorx.jsonl" "$dir/autorx_clean.jsonl")
    tot=$((tot + good)) bad=$((bad + wrong))
    [ -n "${KEEP:-}" ] || rm -f "$f"
  done
  a=$(python3 -I -c "print('%.2f'%($tot/$SEEDS))")
  ab=$(python3 -I -c "print('%.2f'%($bad/$SEEDS))")
  printf '%7s %9s %9s %7s %7s\n' "$e" "$x" "$a" "$xb" "$ab"
  echo "$e $x $a" >>"$dir/table.txt"
done
exec 3<&-

# Eb/N0 where half of a reference count decodes (linear interpolation).
python3 -I - "$dir/table.txt" "$x_ref" "$a_ref" <<'EOF'
import sys
rows = [tuple(map(float, l.split())) for l in open(sys.argv[1]) if l.strip()]
x_ref, a_ref = float(sys.argv[2]), float(sys.argv[3])
def cross(col, ref):
    if ref <= 0:
        return None
    pts = [(r[0], 1 - min(r[col] / ref, 1)) for r in rows]
    for (e0, p0), (e1, p1) in zip(pts, pts[1:]):
        if p0 >= 0.5 > p1:
            return e0 + (p0 - 0.5) / (p0 - p1) * (e1 - e0)
    return None
fmt = lambda v: "not in range" if v is None else "%.2f dB" % v
print("# half of its own clean count:  xng %s, auto_rx %s" % (fmt(cross(1, x_ref)), fmt(cross(2, a_ref))))
big = max(x_ref, a_ref)
print("# half of the larger clean count (%d): xng %s, auto_rx %s" % (big, fmt(cross(1, big)), fmt(cross(2, big))))
EOF
