#!/usr/bin/env bash
# Remote ID over Bluetooth corpus summary: what xng decodes from each capture
# in crates/xng-mode-rid-bt/tests/data against the frames a reference says
# are in it. `cargo test -p xng-mode-rid-bt` is the gate; this prints the
# numbers, and takes extra captures to try.
#
#   bench/rid-bt/run.sh [capture ...]
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
data="$root/crates/xng-mode-rid-bt/tests/data"
xng="${XNG:-$root/target/release/xng}"
[ -x "$xng" ] || xng="$root/target/debug/xng"
[ -x "$xng" ] || { echo "build xng first (cargo build --release)" >&2; exit 1; }

expected() { # frames the reference expects from a corpus capture, or "-"
  python3 - "$data" "$1" <<'PY'
import json, os, sys
data, name = sys.argv[1], os.path.basename(sys.argv[2])
if name == "odid_bt5_lr_sample.pcapng":
    rows = [json.loads(l) for l in open(f"{data}/odid_bt5_lr_sample.expected.jsonl")]
    good = [r for r in rows if r["crc_ok"]]
    print(len(good), sum(1 for r in good if r["c"]["result"] > 0))
else:
    exp = json.load(open(f"{data}/synthetic.expected.json")).get(name)
    print(len(exp["frames"]), len(exp["frames"])) if exp else print("- -")
PY
}

printf '%-34s %9s %9s %9s %9s %7s %7s\n' capture ref-frame xng-frame ref-msg xng-msg bad-crc missed
files=("$@")
[ ${#files[@]} -gt 0 ] || files=("$data"/*.pcap "$data"/*.pcapng "$data"/*.btsnoop)
status=0
for f in "${files[@]}"; do
  log="$("$xng" decode --mode rid-bt "$f" 2>&1 >/dev/null | sed 's/\x1b\[[0-9;]*m//g')"
  frames="$(sed -n 's/.*remote id: \([0-9]*\) frame.*/\1/p' <<<"$log")"
  bad="$(sed -n 's/.*remote id: [0-9]* frame(s), \([0-9]*\) bad CRC.*/\1/p' <<<"$log")"
  missed="$(sed -n 's/.* \([0-9]*\) missed by counter.*/\1/p' <<<"$log")"
  msgs="$(sed -n 's/.*session complete: \([0-9]*\) message.*/\1/p' <<<"$log")"
  read -r ref_frames ref_msgs <<<"$(expected "$f")"
  printf '%-34s %9s %9s %9s %9s %7s %7s\n' "$(basename "$f")" "$ref_frames" "${frames:-?}" "$ref_msgs" "${msgs:-?}" "${bad:-?}" "${missed:-?}"
  if [ "$ref_frames" != "-" ] && { [ "$ref_frames" != "${frames:-}" ] || [ "$ref_msgs" != "${msgs:-}" ]; }; then
    status=1
  fi
done
exit $status
