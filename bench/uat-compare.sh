#!/usr/bin/env bash
# Side-by-side UAT decode counts: xng against FlightAware dump978-fa on the
# same 978 MHz CU8 file at 2.083334 MS/s.
#
# No antenna recording of UAT is public (dump978's sample data is decoded
# frames, not IQ), so by default the file is GENERATED: the 1143 real frames
# of dump978's sample-data.txt.gz are re-modulated by
# crates/xng-mode-uat/examples/uat_synth.rs with a random modulation index,
# carrier offset and timing per burst, white noise, and 8-bit samples. The
# sweep is over burst power to noise power in the 2.083 MHz sample band
# (Eb/N0 is 3 dB higher). Both decoders read the identical file.
#
# A frame counts as correct when its corrected payload equals one that was
# sent (each sent frame at most once); anything else a decoder prints is
# counted as false.
#
# Usage:
#   bench/uat-compare.sh                    # sweep, seeds 1 and 2
#   bench/uat-compare.sh FILE.cu8           # your own recording: counts only
#   SNRS="9 6 4" SEEDS="1 2 3" bench/uat-compare.sh
#
# Needs: git, make, g++, libboost (system, program-options, regex,
# filesystem) and libsoapysdr headers for dump978-fa. dump978 is cloned at a
# pinned commit into $WORK and only executed, never linked or copied.
set -euo pipefail
cd "$(dirname "$0")/.."
WORK="${WORK:-/tmp/xng-uat-compare}"
REF_COMMIT=f40aa9a0d2d0a0067c0c628b44ba316f7049b8ce
SNRS="${SNRS:-30 12 10 9 8 7 6 5 4 3}"
SEEDS="${SEEDS:-1 2}"

cargo build --release -q -p xng-mode-uat --examples
SYNTH="$PWD/target/release/examples/uat_synth"
XNG="$PWD/target/release/examples/uat_decode"

mkdir -p "$WORK"
[ -d "$WORK/dump978" ] || git clone -q https://github.com/flightaware/dump978 "$WORK/dump978"
# Rebuild unless the binary there was built from the pinned commit.
if [ ! -x "$WORK/dump978/dump978-fa" ] ||
   [ "$(cat "$WORK/dump978/.built-from" 2>/dev/null)" != "$REF_COMMIT" ]; then
  git -C "$WORK/dump978" checkout -q "$REF_COMMIT"
  make -C "$WORK/dump978" clean >/dev/null 2>&1 || true
  make -C "$WORK/dump978" -j"$(nproc)" dump978-fa >/dev/null
  echo "$REF_COMMIT" > "$WORK/dump978/.built-from"
fi
REF="$WORK/dump978/dump978-fa"

# Run a decoder to a file; a decoder that fails stops the script instead of
# being scored on whatever it printed first.
run_xng() { "$XNG" "$1" > "$WORK/xng.out"; }
run_ref() { "$REF" --file "$1" --format CU8 --raw-stdout > "$WORK/ref.out" 2>/dev/null; }

if [ $# -ge 1 ]; then
  run_xng "$1"
  run_ref "$1"
  echo "xng:        $(wc -l < "$WORK/xng.out") frames"
  echo "dump978-fa: $(wc -l < "$WORK/ref.out") frames"
  exit 0
fi

zcat "$WORK/dump978/sample-data.txt.gz" > "$WORK/frames.txt"

score() { # $1: decoder output; $2: truth file -> "correct false"
  cut -d';' -f1 "$1" | sort > "$WORK/dec.txt"
  cut -d';' -f1 "$2" | sort > "$WORK/truth.txt"
  local good all
  good=$(comm -12 "$WORK/dec.txt" "$WORK/truth.txt" | wc -l)
  all=$(wc -l < "$WORK/dec.txt")
  echo "$good $((all - good))"
}

printf '%-6s %-5s %-6s %-14s %-14s\n' "SNR" "seed" "sent" "xng ok/false" "dump978 ok/false"
for snr in $SNRS; do
  for seed in $SEEDS; do
    "$SYNTH" "$WORK/frames.txt" "$WORK/uat.cu8" --snr "$snr" --seed "$seed" \
      --truth "$WORK/sent.txt" 2>/dev/null
    sent=$(wc -l < "$WORK/sent.txt")
    run_xng "$WORK/uat.cu8"
    run_ref "$WORK/uat.cu8"
    read -r xg xf <<< "$(score "$WORK/xng.out" "$WORK/sent.txt")"
    read -r rg rf <<< "$(score "$WORK/ref.out" "$WORK/sent.txt")"
    printf '%-6s %-5s %-6s %-14s %-14s\n' "$snr" "$seed" "$sent" "$xg/$xf" "$rg/$rf"
  done
done
# Nothing but noise: every decode is false.
"$SYNTH" "$WORK/frames.txt" "$WORK/uat.cu8" --snr -40 --seed 9 2>/dev/null
run_xng "$WORK/uat.cu8"
run_ref "$WORK/uat.cu8"
printf '%-6s %-5s %-6s %-14s %-14s\n' "noise" "9" "0" \
  "0/$(wc -l < "$WORK/xng.out")" "0/$(wc -l < "$WORK/ref.out")"
