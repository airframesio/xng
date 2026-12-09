#!/usr/bin/env bash
# Side by side: xng rid-bt against Mattbusel/remoteid (MIT), a separate Rust
# Remote ID decoder, on every Bluetooth capture that project ships.
#
# This downloads, builds and runs third-party code. Nothing of it is copied
# into xng; only its printed frames are compared with ours.
#
#   bench/rid-bt/compare-remoteid.sh [workdir]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="${1:-$(mktemp -d)}"
PIN=2179b2f0e6874e6c9065f131445f14d48835959a

mkdir -p "$WORK"
if [ ! -d "$WORK/remoteid" ]; then
  git clone -q https://github.com/Mattbusel/remoteid.git "$WORK/remoteid"
fi
git -C "$WORK/remoteid" checkout -q "$PIN"
(cd "$WORK/remoteid" && cargo build -q --release --features cli --bin remoteid-replay)
(cd "$ROOT" && cargo build -q)

REF="$WORK/remoteid/target/release/remoteid-replay"
XNG="$ROOT/target/debug/xng"
for cap in tests/data/odid_bt5_lr_sample.pcapng tests/data/spoof/cdc_ble_legacy_random2.pcap; do
  name="$(basename "$cap")"
  (cd "$WORK/remoteid" && "$REF" frames "$cap") > "$WORK/ref_$name.jsonl"
  rm -f "$WORK/xng_$name.jsonl"
  "$XNG" decode --mode rid-bt "$WORK/remoteid/$cap" --jsonl "$WORK/xng_$name.jsonl" > /dev/null 2>&1
  python3 -I "$ROOT/bench/rid-bt/compare_frames.py" "$name" "$WORK/ref_$name.jsonl" "$WORK/xng_$name.jsonl"
done
