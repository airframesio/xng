#!/usr/bin/env bash
# Bluetooth corpus run: decodes the vendored off-air capture and a
# generated corpus, checks xng's output against the transmitted packets,
# against Wireshark's dissector (tshark) and against libbtbb, and prints a
# sensitivity table. See README.md here for what each step shows.
#
# Usage: bench/bluetooth/run.sh [--sweep-packets N]
set -euo pipefail
cd "$(dirname "$0")/../.."

packets=200
[ "${1:-}" = "--sweep-packets" ] && packets="$2"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail=0
note() { echo "== $*"; }

cargo build -q --release -p xng-mode-bluetooth --examples
corpus=target/release/examples/bt_corpus
vectors=target/release/examples/bt_classic_vectors
offair=crates/xng-mode-bluetooth/tests/data/btle_offair_ch37_4msps.cs8

note "off-air BLE capture (BTLE project sample, channel 37)"
"$corpus" iq "$offair" --rate 4000000 --channel 37 --pcap "$work/offair.pcap" >"$work/offair.jsonl"
n=$(wc -l <"$work/offair.jsonl")
echo "xng: $n packets (3 in the capture)"
[ "$n" -eq 3 ] || fail=1

note "generated corpus, 30 dB: every packet kind, strong signal"
"$corpus" synth "$work/clean" --snr 30 --repeat 3
"$corpus" iq "$work/clean_ble37.cs8" --rate 4000000 --channel 37 --pcap "$work/clean.pcap" >"$work/clean.jsonl"
"$corpus" iq "$work/clean_classic.cs8" --rate 4000000 --classic --raw >"$work/clean_classic.jsonl"
sent=$(grep -c '"radio":"classic"' "$work/clean_truth.jsonl")
got=$(grep -c . "$work/clean_classic.jsonl" || true)
echo "classic: $got of $sent access codes found"
[ "$got" -ge "$sent" ] || fail=1

if command -v tshark >/dev/null; then
  note "tshark agreement (off-air, then generated)"
  python3 bench/bluetooth/compare_tshark.py "$work/offair.jsonl" "$work/offair.pcap" || fail=1
  python3 bench/bluetooth/compare_tshark.py "$work/clean.jsonl" "$work/clean.pcap" "$work/clean_truth.jsonl" || fail=1
else
  echo "skip: tshark not installed"
fi

note "libbtbb reads xng's Bluetooth Classic encoding"
"$vectors" >"$work/vectors.txt"
if ! diff -q "$work/vectors.txt" crates/xng-mode-bluetooth/tests/data/classic_vectors_libbtbb.txt >/dev/null; then
  echo "MISMATCH: the encoder no longer produces the vendored vectors"
  fail=1
fi
if python3 -c "import ctypes,ctypes.util,sys; ctypes.CDLL(ctypes.util.find_library('btbb') or 'libbtbb.so.1')" 2>/dev/null; then
  python3 bench/bluetooth/check_libbtbb.py "$work/vectors.txt" | tail -1 || fail=1
else
  echo "skip: libbtbb not installed (apt install libbtbb1)"
fi

# The larger corpus lives in airframesio/xng-corpus under iq/bluetooth/
# (see its manifest.jsonl); it is checked when a clone is at $XNG_CORPUS.
if [ -n "${XNG_CORPUS:-}" ] && [ -f "$XNG_CORPUS/iq/bluetooth/manifest.jsonl" ]; then
  note "xng-corpus iq/bluetooth"
  python3 bench/bluetooth/corpus_gate.py "$XNG_CORPUS/iq/bluetooth" "$corpus" || fail=1
else
  echo "skip: XNG_CORPUS not set, the xng-corpus Bluetooth files were not checked"
fi

note "sensitivity sweep ($packets packets per step, white noise, Es/N0 in the 1 MHz symbol bandwidth)"
"$corpus" sweep --packets "$packets"

exit $fail
