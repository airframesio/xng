#!/usr/bin/env bash
# Corpus comparison for the Wi-Fi NAN Remote ID decoder.
#
# For every capture (the vendored public sample, the synthetic corpus, and
# any pcap passed on the command line, placed in bench/rid-nan/corpus/ or
# found in $XNG_CORPUS/iq/rid-nan/)
# this compares xng with two references:
#
#   tshark              every NAN frame, field by field
#   opendroneid-core-c  which frames yield a Remote ID payload
#
# xng passes when it reads every well-formed capture exactly as tshark
# does and hands on every frame the reference receiver accepts. The
# malformed capture holds frames built to be broken: tshark's reading of
# those is printed but is not a pass/fail reference, and the script says so
# in its output.
#
# Needs tshark, python3, a C compiler, and network access to fetch the
# reference library (or ODID_REF_DIR pointing at libopendroneid sources).
#
#   bench/rid-nan/compare.sh [more.pcap ...]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$(mktemp -d)"

cargo build --manifest-path "$root/Cargo.toml" -p xng-mode-rid-nan --example nan_pcap
xng="$root/target/debug/examples/nan_pcap"

ref="${ODID_REF_DIR:-$work/odid}"
if [ ! -f "$ref/wifi.c" ]; then
  mkdir -p "$ref"
  for f in opendroneid.c opendroneid.h wifi.c odid_wifi.h; do
    curl -fsS -m 60 -o "$ref/$f" \
      "https://raw.githubusercontent.com/opendroneid/opendroneid-core-c/master/libopendroneid/$f"
  done
fi
"${CC:-cc}" -O1 -I"$ref" -o "$work/odid_ref" "$here/odid_ref.c" "$ref/opendroneid.c" "$ref/wifi.c" -lm

python3 "$here/gen_corpus.py" "$work"
caps=("$root/crates/xng-mode-rid-nan/tests/data/odid_wifi_sample.pcap" "$work/synthetic.pcap" "$work/synthetic-malformed.pcap")
shopt -s nullglob
caps+=("$here"/corpus/*.pcap)
if [ -n "${XNG_CORPUS:-}" ]; then
  # A clone of airframesio/xng-corpus: every capture there except the
  # three already listed above.
  for cap in "$XNG_CORPUS"/iq/rid-nan/*.pcap; do
    case "$(basename "$cap")" in odid_wifi_sample.pcap|synthetic.pcap|synthetic-malformed.pcap) ;; *) caps+=("$cap") ;; esac
  done
fi
caps+=("$@")

fail=0
printf '%-28s %5s %12s %8s %8s %9s %9s\n' capture nan tshark-diff xng-rid ref-rid xng-only ref-only
for cap in "${caps[@]}"; do
  name="$(basename "$cap")"
  "$xng" --tsv "$cap" > "$work/x.tsv"
  "$here/tshark-ref.sh" "$cap" > "$work/t.tsv"
  nan=$(wc -l < "$work/x.tsv")
  differ=$(diff "$work/t.tsv" "$work/x.tsv" | grep -c '^[<>]' || true)
  if [ "$differ" -ne 0 ]; then
    if [[ "$name" == *malformed* ]]; then
      echo "$name: $differ lines differ from tshark (not a failure: these frames are broken on purpose)"
    else
      fail=1
      echo "$name: FAIL, $differ lines differ from tshark:"
      diff "$work/t.tsv" "$work/x.tsv" | head -20 || true
    fi
  fi
  "$xng" --rid "$cap" | cut -f1 | sort > "$work/x.rid"
  "$xng" --frames "$cap" | "$work/odid_ref" | awk -F'\t' '$2 == 1 { print $1 }' | sort > "$work/r.rid"
  ref_only=$(comm -13 "$work/x.rid" "$work/r.rid" | wc -l)
  xng_only=$(comm -23 "$work/x.rid" "$work/r.rid" | wc -l)
  if [ "$ref_only" -ne 0 ]; then
    fail=1
    echo "$name: FAIL, the reference accepts frames xng drops: $(comm -13 "$work/x.rid" "$work/r.rid" | tr '\n' ' ')"
  fi
  printf '%-28s %5s %12s %8s %8s %9s %9s\n' "$name" "$nan" "$differ" \
    "$(wc -l < "$work/x.rid")" "$(wc -l < "$work/r.rid")" "$xng_only" "$ref_only"
done
echo "work files kept in $work"
exit $fail
