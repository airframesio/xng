#!/usr/bin/env bash
# Analog video benchmark and regression gate.
#
#   bench/atv/run.sh            gate only (what CI runs)
#   bench/atv/run.sh --compare  also run the reference "reshape" receiver
#                               (reshape_ref.py, needs numpy) on the same
#                               samples and print both picture scores
#
# 1. Sensitivity sweep on the synthetic transmitter (PAL and NTSC, 20 MS/s):
#    the receiver must lock, name the right system and keep the luma PSNR of
#    its picture above a floor at each carrier-to-noise ratio.
# 2. Off-air: the PySDR analog FPV recording (NTSC, 5925 MHz, 10 MS/s), when
#    it can be fetched: must lock as NTSC color at the camera's line rate.
#    It is not vendored (CC BY-NC-SA). It is looked for in this order:
#    ATV_OFFAIR=/path/to/file, then $XNG_CORPUS/iq/analog-video/ (a clone of
#    airframesio/xng-corpus, see bench/README.md), then the PySDR repository.
#    Without any of them the off-air gate is skipped and says so.
set -euo pipefail
cd "$(dirname "$0")/../.."

COMPARE=0
[ "${1:-}" = "--compare" ] && COMPARE=1
WORK="${ATV_BENCH_DIR:-target/atv-bench}"
mkdir -p "$WORK"
cargo build --release -q -p xng-mode-atv --example atv_sweep --example atv_decode
SWEEP=target/release/examples/atv_sweep
DECODE=target/release/examples/atv_decode
fail=0

# standard cnr floor(dB PSNR)
FLOORS="pal clean 23.7
pal 12 21.2
pal 6 15.7
ntsc clean 25.3
ntsc 12 22.6
ntsc 6 17.3"

for std in pal ntsc; do
  args=(--standard "$std" --rate 20e6 --cnr x,12,6 --duration 0.3 --out "$WORK/out")
  [ $COMPARE = 1 ] && args+=(--write-iq "$WORK/$std")
  "$SWEEP" "${args[@]}" > "$WORK/$std.jsonl"
done

while read -r std cnr floor; do
  line=$(python3 - "$WORK/$std.jsonl" "$cnr" <<'PY'
import json, sys
want = None if sys.argv[2] == "clean" else float(sys.argv[2])
for l in open(sys.argv[1]):
    d = json.loads(l)
    if d["cnr_db"] == want:
        print(d["locked"], d["detected"], d["luma_psnr_db"], d["lost"], round(d["realtime_x"], 2))
PY
)
  read -r locked detected psnr lost speed <<< "$line"
  if [ "$locked" != "True" ] || [ "$detected" != "$std" ] || [ "$lost" != "0" ]; then
    echo "REGRESSION: $std at $cnr dB: locked=$locked system=$detected lost=$lost"; fail=1
  elif python3 -c "import sys; sys.exit(0 if float('$psnr') >= float('$floor') else 1)"; then
    echo "ok: $std at $cnr dB: luma PSNR $psnr dB (floor $floor), ${speed}x real time"
  else
    echo "REGRESSION: $std at $cnr dB: luma PSNR $psnr dB (floor $floor)"; fail=1
  fi
  if [ $COMPARE = 1 ]; then
    label=$([ "$cnr" = clean ] && echo clean || echo "${cnr}dB")
    python3 bench/atv/reshape_ref.py "$WORK/${std}_$label.cf32" --rate 20e6 --standard "$std" \
      --start 0.0123 --card "$WORK/out/${std}_card.ppm" --xng "$WORK/out/${std}_$label.ppm" \
      --out "$WORK/out/ref_${std}_$label.pgm" | sed 's/^/    /'
  fi
done <<< "$FLOORS"

# Off-air sample.
NAME=ntsc_remy_10MHz_5925Hz_500ksamples_cf32.iq
SUM=8c2333aeadfa5e137d1cc6eea932a193979756e7af8ce41046ada3142481b581
OFFAIR="${ATV_OFFAIR:-}"
if [ -z "$OFFAIR" ] && [ -n "${XNG_CORPUS:-}" ] && [ -f "$XNG_CORPUS/iq/analog-video/$NAME" ]; then
  OFFAIR="$XNG_CORPUS/iq/analog-video/$NAME"
fi
OFFAIR="${OFFAIR:-$WORK/$NAME}"
if [ ! -f "$OFFAIR" ]; then
  curl -fsSL --retry 3 -o "$OFFAIR" \
    "https://raw.githubusercontent.com/777arc/PySDR/refs/heads/master/figure-generating-scripts/$NAME" || rm -f "$OFFAIR"
fi
if [ -f "$OFFAIR" ] && echo "$SUM  $OFFAIR" | sha256sum -c --status; then
  if "$DECODE" "$OFFAIR" --rate 10e6 --json --out "$WORK/offair" 2>/dev/null | tail -1 | python3 -c "
import json, sys
r = json.loads(sys.stdin.readline())
ok = r['standard'] == 'ntsc' and r['color'] and r['interlaced'] and r['lock'] > 0.98 and abs(r['line_hz'] - 15734.5) < 1.0
print(('ok' if ok else 'REGRESSION') + ': off-air NTSC: system %s, color %s, line %.2f Hz, lock %.3f, S/N %.1f dB, deviation %.2f MHz'
      % (r['standard'], r['color'], r['line_hz'], r['lock'], r['snr_db'], r['deviation_hz'] / 1e6))
sys.exit(0 if ok else 1)"; then :; else fail=1; fi
else
  echo "SKIPPED: off-air sample not available (download failed or checksum mismatch); the off-air gate did not run"
fi
exit $fail
