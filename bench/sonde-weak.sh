#!/usr/bin/env bash
# RS41 weak-signal comparison: frames decoded vs Eb/N0 on the auto_rx RS41
# sample (bench/data/sonde_96k.cf32) with calibrated noise added, the method
# of radiosonde_auto_rx's auto_rx/test/generate_lowsnr.py.
#
# xng is always measured. Set both of these to also measure auto_rx's RS41
# chain (fsk_demod + rs41mod --softin, as auto_rx runs it) on the very same
# noisy files; build them from a radiosonde_auto_rx checkout
# (`make -C utils fsk_demod`, `make -C demod/mod rs41mod`). They stay
# outside this repository.
#   FSK_DEMOD=/path/to/fsk_demod RS41MOD=/path/to/rs41mod bench/sonde-weak.sh
#
# Options (env): FROM, TO, STEP (dB), SEEDS, OFFSET (Hz).
set -euo pipefail
cd "$(dirname "$0")/.."

FROM="${FROM:-5.5}"
TO="${TO:-11}"
STEP="${STEP:-0.5}"
SEEDS="${SEEDS:-2}"
OFFSET="${OFFSET:-0}"
IN=bench/data/sonde_96k.cf32
[ -f "$IN" ] || bench/fetch-fixtures.sh sonde_96k.cf32

args=(--input "$IN" --from "$FROM" --to "$TO" --step "$STEP" --seeds "$SEEDS" --offset-hz "$OFFSET" --ref 119)

if [ -z "${FSK_DEMOD:-}" ] || [ -z "${RS41MOD:-}" ]; then
  cargo run --release -q -p xng-mode-sonde --example ebno_sweep -- "${args[@]}"
  exit 0
fi

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cargo run --release -q -p xng-mode-sonde --example ebno_sweep -- "${args[@]}" --json --write "$dir" >"$dir/xng.jsonl"

# auto_rx's RS41 chain (auto_rx/autorx/decode.py): 48 kS/s cs16 into
# fsk_demod, soft bits into rs41mod. Counts distinct frame numbers.
autorx() {
  "$FSK_DEMOD" --cs16 -b -10000 -u 10000 -s --nsym=300 -p 5 --mask 5000 2 48000 4800 "$1" - 2>/dev/null |
    "$RS41MOD" --ecc --ptu --crc --softin -i --json 2>/dev/null |
    { grep -o '"frame": *[0-9]*' || true; } | sort -u | wc -l
}

printf '%8s %10s %10s\n' "Eb/N0" "xng" "auto_rx"
while read -r line; do
  e=$(python3 -c "import json,sys;print('%.1f'%json.loads(sys.argv[1])['ebno_db'])" "$line")
  x=$(python3 -c "import json,sys;print('%.1f'%json.loads(sys.argv[1])['frames'])" "$line")
  tot=0
  for ((s = 0; s < SEEDS; s++)); do
    f=$(printf '%s/rs41_%04.1fdB_s%d.cs16' "$dir" "$e" "$s")
    tot=$((tot + $(autorx "$f")))
  done
  a=$(python3 -c "print('%.1f'%($tot/$SEEDS))")
  printf '%8s %10s %10s\n' "$e" "$x" "$a"
done <"$dir/xng.jsonl"
echo "(frames of 119, averaged over $SEEDS noise seeds)"
