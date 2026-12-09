#!/usr/bin/env bash
# Fetch the public DJI DroneID recordings into bench/data/droneid/ and
# check them against crates/xng-mode-droneid/tests/corpus.tsv.
#
# Sources, in order:
#   1. XNG_CORPUS=/path/to/xng-corpus  copies from $XNG_CORPUS/iq/dji-droneid/
#   2. otherwise the upstream repository the recordings were published in
#      (RUB-SysSec/DroneSecurity, pinned to a commit). They are not
#      redistributed with xng: that repository is AGPL-3.0.
#
# Then: cargo test -p xng-mode-droneid --test corpus -- --nocapture
set -euo pipefail
cd "$(dirname "$0")/.."

LIST=crates/xng-mode-droneid/tests/corpus.tsv
UPSTREAM="https://raw.githubusercontent.com/RUB-SysSec/DroneSecurity/9ff819843bee48fb140a0704ec78aff757896dea/samples"
DST=bench/data/droneid
mkdir -p "$DST"

fail=0
while IFS=$'\t' read -r file sum _; do
  case "$file" in ''|\#*) continue ;; esac
  dst="$DST/$file"
  if [ -f "$dst" ] && echo "$sum  $dst" | sha256sum -c --status 2>/dev/null; then
    echo "ok (cached): $file"; continue
  fi
  if [ -n "${XNG_CORPUS:-}" ]; then
    src="$XNG_CORPUS/iq/dji-droneid/$file"
    if [ ! -f "$src" ]; then echo "missing in corpus: $src"; fail=1; continue; fi
    cp "$src" "$dst"
  else
    curl -fsSL --retry 3 -o "$dst" "$UPSTREAM/$file"
  fi
  if echo "$sum  $dst" | sha256sum -c --status; then
    echo "ok: $file"
  else
    echo "CHECKSUM MISMATCH: $file"; rm -f "$dst"; fail=1
  fi
done < "$LIST"
exit $fail
